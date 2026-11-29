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

use std::ffi::{c_int, c_void};
use std::path::PathBuf;
use std::process::Command;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tiff_core::alloc::{AllocTracker, OpenOptions};
use tiff_core::error::TiffError;
use tiff_core::tags::{
    COMPRESSION_ZSTD, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG, PREDICTOR_FLOATINGPOINT,
    PREDICTOR_HORIZONTAL, PREDICTOR_NONE, SAMPLEFORMAT_IEEEFP, SAMPLEFORMAT_UINT,
    TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION, TIFFTAG_IMAGELENGTH, TIFFTAG_IMAGEWIDTH,
    TIFFTAG_PHOTOMETRIC, TIFFTAG_PLANARCONFIG, TIFFTAG_PREDICTOR, TIFFTAG_ROWSPERSTRIP,
    TIFFTAG_SAMPLEFORMAT, TIFFTAG_SAMPLESPERPIXEL, TIFFTAG_ZSTD_LEVEL,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, NoopCodecIoContext};
use tiff_io::{FileIo, NoopDiagnosticHandler, TagValue};

use super::{check_zstd_code, ffi, non_null_handle, ZstdCodec};
use crate::codec::{ChunkInfo, CompressionCodec};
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

extern "C" {
    fn ZSTD_compressStream2(
        cctx: *mut ffi::ZstdCCtx,
        output: *mut ffi::ZstdOutBuffer,
        input: *mut ffi::ZstdInBuffer,
        end_op: c_int,
    ) -> usize;
}

const ZSTD_C_WINDOW_LOG: c_int = 101;
const ZSTD_C_CHECKSUM_FLAG: c_int = 201;
const ZSTD_E_CONTINUE: c_int = 0;
const ZSTD_E_END: c_int = 2;

fn dir_snapshot(predictor: u16, sample_format: u16, bps: u16) -> CodecDirSnapshot {
    CodecDirSnapshot {
        width: 16,
        length: 16,
        bits_per_sample: bps,
        samples_per_pixel: 3,
        sample_format,
        compression: COMPRESSION_ZSTD,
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

fn custom_zstd_registry() -> CodecRegistry {
    let reg = CodecRegistry::new();
    reg.register_codec(Box::new(ZstdCodec::new()));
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

fn encode_streaming_zstd_with_window_log(input: &[u8], window_log: i32) -> Vec<u8> {
    encode_streaming_zstd_opts(input, window_log, false)
}

fn encode_streaming_zstd_opts(input: &[u8], window_log: i32, checksum: bool) -> Vec<u8> {
    let mut cctx = super::ZstdCCtxGuard::new().unwrap();
    cctx.set_param(ffi::ZSTD_C_COMPRESSION_LEVEL, 19).unwrap();
    // SAFETY: `cctx.ptr` is uniquely owned and `ZSTD_C_WINDOW_LOG` is a valid cParam.
    let rc = unsafe { ffi::ZSTD_CCtx_setParameter(cctx.ptr.as_ptr(), ZSTD_C_WINDOW_LOG, window_log) };
    check_zstd_code(rc, "set windowLog").unwrap();
    if checksum {
        cctx.set_param(ZSTD_C_CHECKSUM_FLAG, 1).unwrap();
    }

    // SAFETY: `ZSTD_compressBound` returns a safe upper bound.
    let bound = unsafe { ffi::ZSTD_compressBound(input.len()) } + 256;
    let mut out = vec![0u8; bound];
    let mid = input.len() / 2;
    let mut out_buf = ffi::ZstdOutBuffer {
        dst: out.as_mut_ptr().cast::<c_void>(),
        size: out.len(),
        pos: 0,
    };
    let mut in1 = ffi::ZstdInBuffer {
        src: input[..mid].as_ptr().cast::<c_void>(),
        size: mid,
        pos: 0,
    };
    // SAFETY: buffers are valid disjoint slices and `ZSTD_compressStream2` with `ZSTD_E_CONTINUE`
    // emits a streaming frame header without `Single_Segment_Flag`.
    let rc1 =
        unsafe { ZSTD_compressStream2(cctx.ptr.as_ptr(), &mut out_buf, &mut in1, ZSTD_E_CONTINUE) };
    check_zstd_code(rc1, "compressStream2(continue)").unwrap();

    let mut in2 = ffi::ZstdInBuffer {
        src: input[mid..].as_ptr().cast::<c_void>(),
        size: input.len() - mid,
        pos: 0,
    };
    // SAFETY: buffers are valid disjoint slices.
    let rc2 = unsafe { ZSTD_compressStream2(cctx.ptr.as_ptr(), &mut out_buf, &mut in2, ZSTD_E_END) };
    check_zstd_code(rc2, "compressStream2(end)").unwrap();
    out.truncate(out_buf.pos);
    out
}

#[test]
fn version_identity_tags_and_predictors() {
    assert!(ZstdCodec::library_version() >= 10500);
    let (min_lvl, max_lvl) = ZstdCodec::level_bounds();
    assert!(min_lvl < 0 && max_lvl >= 19);

    let mut codec = ZstdCodec::default();
    assert_eq!(codec.scheme(), COMPRESSION_ZSTD);
    assert_eq!(codec.name(), "ZSTD");
    assert!(codec.supports_predictor());
    assert!(!codec.codec_fields().is_empty());
    assert_eq!(codec.compression_level(), 9);
    assert_eq!(
        codec.max_compression_ratio(&dir_snapshot(PREDICTOR_NONE, SAMPLEFORMAT_UINT, 8)),
        0
    );
    assert_eq!(codec.vget_field(TIFFTAG_PREDICTOR), None);
    codec.set_max_ratio(50_000);

    // Valid level updates via I32 / U16 / U32
    assert!(codec
        .vset_field(TIFFTAG_ZSTD_LEVEL, CodecFieldVal::I32(-5))
        .unwrap());
    assert_eq!(codec.compression_level(), -5);
    assert_eq!(
        codec.vget_field(TIFFTAG_ZSTD_LEVEL),
        Some(CodecFieldVal::I32(-5))
    );
    assert!(codec
        .vset_field(TIFFTAG_ZSTD_LEVEL, CodecFieldVal::U16(3))
        .unwrap());
    assert!(codec
        .vset_field(TIFFTAG_ZSTD_LEVEL, CodecFieldVal::U32(19))
        .unwrap());

    // Invalid levels
    for bad in [
        CodecFieldVal::I32(min_lvl - 1),
        CodecFieldVal::I32(max_lvl + 1),
        CodecFieldVal::U32(u32::MAX),
        CodecFieldVal::F64(3.0),
    ] {
        assert!(matches!(
            codec.vset_field(TIFFTAG_ZSTD_LEVEL, bad),
            Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_ZSTD_LEVEL,
                ..
            })
        ));
    }

    // Predictor vset / vget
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
    assert!(!codec.vset_field(99999, CodecFieldVal::I32(1)).unwrap());
    assert_eq!(codec.vget_field(99999), None);

    // Clone, setup, pre, cleanup
    let mut cloned = codec.clone();
    let boxed = cloned.clone_codec();
    assert_eq!(boxed.scheme(), COMPRESSION_ZSTD);
    assert!(cloned
        .setup_encode(&dir_snapshot(99, SAMPLEFORMAT_UINT, 8))
        .is_err());

    let mut io = NoopCodecIoContext::default();
    for bps in [8u16, 16, 32, 64] {
        let dir = dir_snapshot(PREDICTOR_HORIZONTAL, SAMPLEFORMAT_UINT, bps);
        cloned.setup_encode(&dir).unwrap();
        cloned.setup_decode(&dir, &mut io).unwrap();
    }
    cloned
        .pre_encode(0, &dir_snapshot(PREDICTOR_NONE, SAMPLEFORMAT_UINT, 8))
        .unwrap();
    cloned
        .pre_decode(0, &dir_snapshot(PREDICTOR_NONE, SAMPLEFORMAT_UINT, 8))
        .unwrap();
    assert!(matches!(
        cloned.setup_encode(&dir_snapshot(PREDICTOR_HORIZONTAL, SAMPLEFORMAT_UINT, 4)),
        Err(TiffError::Unsupported(_))
    ));
    for bps in [16u16, 24, 32, 64] {
        cloned
            .setup_encode(&dir_snapshot(PREDICTOR_FLOATINGPOINT, SAMPLEFORMAT_IEEEFP, bps))
            .unwrap();
    }
    assert!(matches!(
        cloned.setup_encode(&dir_snapshot(PREDICTOR_FLOATINGPOINT, SAMPLEFORMAT_UINT, 32)),
        Err(TiffError::Unsupported(_))
    ));
    assert!(matches!(
        cloned.setup_decode(
            &dir_snapshot(PREDICTOR_FLOATINGPOINT, SAMPLEFORMAT_IEEEFP, 8),
            &mut io
        ),
        Err(TiffError::Unsupported(_))
    ));
    assert_eq!(
        cloned.vget_field(TIFFTAG_PREDICTOR),
        Some(CodecFieldVal::U16(PREDICTOR_HORIZONTAL))
    );
    cloned.cleanup();
    assert_eq!(cloned.vget_field(TIFFTAG_PREDICTOR), None);
}

#[test]
fn roundtrip_levels_uniform_and_multiframe() {
    let payload: Vec<u8> = (0..16384u32)
        .map(|i| ((i * 73) ^ (i >> 4)) as u8)
        .collect();
    let mut tracker = tracker_unlimited();
    let mut io = NoopCodecIoContext::default();
    let dir = dir_snapshot(PREDICTOR_NONE, SAMPLEFORMAT_UINT, 8);

    let mut enc = ZstdCodec::new();
    let mut dec = ZstdCodec::new();
    enc.setup_encode(&dir).unwrap();
    dec.setup_decode(&dir, &mut io).unwrap();

    for level in [-5, -1, 1, 9, 19, 22] {
        enc.vset_field(TIFFTAG_ZSTD_LEVEL, CodecFieldVal::I32(level))
            .unwrap();
        let mut compressed = vec![0x55; 2];
        enc.encode_chunk(&payload, &mut compressed, &chunk_info(payload.len()), &mut tracker)
            .unwrap();
        assert_eq!(&compressed[..2], &[0x55, 0x55]);
        let mut out = vec![0u8; payload.len()];
        let n = dec
            .decode_chunk(
                &compressed[2..],
                &mut out,
                &chunk_info(payload.len()),
                &mut tracker,
            )
            .unwrap();
        assert_eq!(n, payload.len());
        assert_eq!(out, payload);
    }

    // Uniform 256 KiB strip compresses tightly with RLE blocks and must decode cleanly.
    let zeros = vec![0u8; 256 * 1024];
    let mut zcomp = Vec::new();
    enc.encode_chunk(&zeros, &mut zcomp, &chunk_info(zeros.len()), &mut tracker)
        .unwrap();
    let mut zout = vec![0xAAu8; zeros.len()];
    let zn = dec
        .decode_chunk(&zcomp, &mut zout, &chunk_info(zeros.len()), &mut tracker)
        .unwrap();
    assert_eq!(zn, zeros.len());
    assert_eq!(zout, zeros);

    // Concatenated Zstd frames or trailing garbage: stop cleanly after first complete frame (`tif_zstd.c`).
    let p1 = b"Zstd multi-frame part A! ";
    let p2 = b"Zstd multi-frame part B!";
    let mut f1 = Vec::new();
    let mut f2 = Vec::new();
    enc.encode_chunk(p1, &mut f1, &chunk_info(p1.len()), &mut tracker)
        .unwrap();
    enc.encode_chunk(p2, &mut f2, &chunk_info(p2.len()), &mut tracker)
        .unwrap();
    let combined = [f1.as_slice(), f2.as_slice()].concat();
    let mut multi_out = vec![0u8; p1.len() + p2.len()];
    let mn = dec
        .decode_chunk(
            &combined,
            &mut multi_out,
            &chunk_info(p1.len()),
            &mut tracker,
        )
        .unwrap();
    assert_eq!(mn, p1.len());
    assert_eq!(&multi_out[..mn], p1);

    let trailing_garbage = [f1.as_slice(), &[0xFF, 0x00, 0x11, 0x22, 0x33]].concat();
    let mut trail_out = vec![0u8; p1.len() + 16];
    let tn = dec
        .decode_chunk(
            &trailing_garbage,
            &mut trail_out,
            &chunk_info(p1.len()),
            &mut tracker,
        )
        .unwrap();
    assert_eq!(tn, p1.len());
    assert_eq!(&trail_out[..tn], p1);
}

#[test]
fn window_log_max_and_error_guards() {
    let mut codec = ZstdCodec::new();
    let mut tracker = tracker_unlimited();

    // Construct a streaming Zstd frame (contentSize=UNKNOWN) with windowLog=22 (4 MiB).
    let data: Vec<u8> = (0..262_144u32)
        .map(|i| ((i * 131) ^ (i >> 7)) as u8)
        .collect();
    let stream_w22 = encode_streaming_zstd_with_window_log(&data, 22);

    // Verify it succeeds when tracker is unlimited (windowLogMax=27 >= 22).
    let mut ok_out = vec![0u8; data.len()];
    let n = codec
        .decode_chunk(&stream_w22, &mut ok_out, &chunk_info(data.len()), &mut tracker)
        .unwrap();
    assert_eq!(n, data.len());
    assert_eq!(ok_out, data);

    // Tight single-alloc limit (64 KiB -> windowLogMax = 16) must reject windowLog=22!
    let mut tight_single = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(64 * 1024));
    let mut out_tight = vec![0u8; data.len()];
    let err_w = codec
        .decode_chunk(
            &stream_w22,
            &mut out_tight,
            &chunk_info(0),
            &mut tight_single,
        )
        .unwrap_err();
    assert!(matches!(
        err_w,
        TiffError::AllocationLimitExceeded {
            cumulated: false,
            ..
        }
    ));

    // Tight cumulated limit below 1024 bytes rejects before calling libzstd.
    let mut tight_cum = AllocTracker::new(&OpenOptions::new().with_max_cumulated_mem_alloc(512));
    assert!(matches!(
        codec.decode_chunk(&stream_w22, &mut out_tight, &chunk_info(0), &mut tight_cum),
        Err(TiffError::AllocationLimitExceeded {
            cumulated: true,
            ..
        })
    ));

    // Cumulated limit that passes compute_window_log_max (windowLogMax=15=32KiB) yet hits
    // ZSTD_ERROR_FRAME_PARAMETER_WINDOW_TOO_LARGE inside ZSTD_decompressStream (`rev-cov-s4` P2).
    let mut tight_cum_win =
        AllocTracker::new(&OpenOptions::new().with_max_cumulated_mem_alloc(48 * 1024));
    assert!(matches!(
        codec.decode_chunk(&stream_w22, &mut out_tight, &chunk_info(0), &mut tight_cum_win),
        Err(TiffError::AllocationLimitExceeded {
            cumulated: true,
            ..
        })
    ));

    // Pre-decode tracker.check_limit rejects expected_decoded_bytes exceeding single limit.
    let mut pre_limit_tracker =
        AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(128));
    let mut pre_out = vec![0u8; 256];
    assert!(matches!(
        codec.decode_chunk(&stream_w22, &mut pre_out, &chunk_info(256), &mut pre_limit_tracker),
        Err(TiffError::AllocationLimitExceeded {
            cumulated: false,
            ..
        })
    ));

    // Forged Window_Descriptor requesting windowLog = 31 (2 GiB) rejected under unlimited DEFAULT_WINDOW_LOG_MAX (27)!
    let mut forged_w31 = stream_w22.clone();
    assert_eq!(forged_w31[4], 0x00); // Single_Segment_Flag == 0
    forged_w31[5] = 0xA8; // exponent = 21 -> windowLog = 10 + 21 = 31 (2 GiB)
    let err_default_cap = codec
        .decode_chunk(&forged_w31, &mut out_tight, &chunk_info(data.len()), &mut tracker)
        .unwrap_err();
    assert!(matches!(err_default_cap, TiffError::Codec { .. }));

    // Re-prepare with another windowLogMax update to verify dctx parameter switching.
    let mut med_tracker =
        AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(16 * 1024 * 1024));
    let n2 = codec
        .decode_chunk(
            &stream_w22,
            &mut out_tight,
            &chunk_info(data.len()),
            &mut med_tracker,
        )
        .unwrap();
    assert_eq!(n2, data.len());

    // Stream content size exceeds output buffer -> overlong last-strip prefix tolerance!
    let mut single_frame = Vec::new();
    codec
        .encode_chunk(b"1234567890ABCDEF", &mut single_frame, &chunk_info(16), &mut tracker)
        .unwrap();
    let mut small = [0u8; 8];
    assert_eq!(
        codec
            .decode_chunk(&single_frame, &mut small, &chunk_info(8), &mut tracker)
            .unwrap(),
        8
    );
    assert_eq!(&small, b"12345678");
    assert!(matches!(
        codec.decode_chunk(&single_frame, &mut small, &chunk_info(16), &mut tracker),
        Err(TiffError::Codec { .. })
    ));

    // Bomb checks against declared content_size, streaming output, and exact-ratio probe pass.
    let mut comp_1k = Vec::new();
    let zeros_1k = vec![0u8; 1024];
    codec
        .encode_chunk(&zeros_1k, &mut comp_1k, &chunk_info(1024), &mut tracker)
        .unwrap();
    codec.set_max_ratio(2);
    let mut out_1k = vec![0u8; 1024];
    assert!(matches!(
        codec.decode_chunk(&comp_1k, &mut out_1k, &chunk_info(0), &mut tracker),
        Err(TiffError::CompressionBomb { .. })
    ));
    // Padded trailing garbage passes pre-check yet fails post-decode consumed-ratio bomb check.
    let mut padded_bomb = comp_1k.clone();
    padded_bomb.extend_from_slice(&[0u8; 200]);
    codec.set_max_ratio(6);
    assert!(matches!(
        codec.decode_chunk(&padded_bomb, &mut out_1k, &chunk_info(0), &mut tracker),
        Err(TiffError::CompressionBomb { .. })
    ));
    codec.set_max_ratio(2);
    assert!(matches!(
        codec.decode_chunk(&stream_w22, &mut out_tight, &chunk_info(0), &mut tracker),
        Err(TiffError::CompressionBomb { .. })
    ));
    // Exact ratio fit (`cap == exact_bytes.len() < out.len()`) and probing bomb / truncation.
    let probe_src = vec![0x5Au8; 4096];
    let mut len_guess = encode_streaming_zstd_with_window_log(&probe_src, 10).len();
    let (exact_bytes, exact_stream) = loop {
        let candidate = vec![0x5Au8; len_guess * 100];
        let stream = encode_streaming_zstd_with_window_log(&candidate, 10);
        if stream.len() == len_guess {
            break (candidate, stream);
        }
        len_guess = stream.len();
    };
    codec.set_max_ratio(100);
    let mut exact_out = vec![0u8; exact_bytes.len() + 64];
    let exact_n = codec
        .decode_chunk(&exact_stream, &mut exact_out, &chunk_info(0), &mut tracker)
        .unwrap();
    assert_eq!(exact_n, exact_bytes.len());
    assert_eq!(&exact_out[..exact_n], &exact_bytes);
    // Streaming frame where cap < out.len() hits probing when frame exceeds ratio.
    codec.set_max_ratio(1);
    assert!(matches!(
        codec.decode_chunk(&exact_stream, &mut exact_out, &chunk_info(0), &mut tracker),
        Err(TiffError::CompressionBomb { .. })
    ));
    // Exact-cap frame truncated in checksum hits probing with `out_buf.pos == 0` -> Codec error.
    let mut cs_guess = encode_streaming_zstd_opts(&probe_src, 10, true).len() - 2;
    let (cs_bytes, cs_stream) = loop {
        let candidate = vec![0x5Au8; cs_guess * 100];
        let stream = encode_streaming_zstd_opts(&candidate, 10, true);
        if stream.len() - 2 == cs_guess {
            break (candidate, stream);
        }
        cs_guess = stream.len() - 2;
    };
    codec.set_max_ratio(100);
    let mut cs_out = vec![0u8; cs_bytes.len() + 64];
    assert!(matches!(
        codec.decode_chunk(
            &cs_stream[..cs_stream.len() - 2],
            &mut cs_out,
            &chunk_info(0),
            &mut tracker
        ),
        Err(TiffError::Codec { .. })
    ));
    codec.set_max_ratio(100_000);
    // Post-decode tracker.check_limit on both `rc == 0` and overlong output (`windowLog=10` fits `max_single=64KiB`).
    let stream_100k = encode_streaming_zstd_with_window_log(&vec![0x5Au8; 100 * 1024], 10);
    let mut post_lim = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(64 * 1024));
    let mut out_100k = vec![0u8; 100 * 1024];
    assert!(matches!(
        codec.decode_chunk(&stream_100k, &mut out_100k, &chunk_info(0), &mut post_lim),
        Err(TiffError::AllocationLimitExceeded {
            cumulated: false,
            ..
        })
    ));
    let mut out_80k = vec![0u8; 80 * 1024];
    assert!(matches!(
        codec.decode_chunk(&stream_100k, &mut out_80k, &chunk_info(0), &mut post_lim),
        Err(TiffError::AllocationLimitExceeded {
            cumulated: false,
            ..
        })
    ));

    // Direct C guard error checks.
    let mut cctx_guard = super::ZstdCCtxGuard::new().unwrap();
    assert!(cctx_guard.set_param(999_999, 1).is_err());
    let mut tiny_z = [0u8; 2];
    assert!(cctx_guard.compress_into(b"too short zstd dst", &mut tiny_z).is_err());
    let mut dctx_guard = super::ZstdDCtxGuard::new().unwrap();
    assert!(dctx_guard.prepare(99).is_err());

    // Unknown-content-size stream longer than strip fills `out` cleanly; truncated stream still fails!
    let mut small_stream = vec![0u8; 1024];
    assert_eq!(
        codec
            .decode_chunk(&stream_w22, &mut small_stream, &chunk_info(1024), &mut tracker)
            .unwrap(),
        1024
    );
    assert_eq!(&small_stream[..], &data[..1024]);
    assert!(matches!(
        codec.decode_chunk(
            &stream_w22[..20],
            &mut out_tight,
            &chunk_info(data.len()),
            &mut tracker
        ),
        Err(TiffError::Codec { .. })
    ));

    // Invalid frame header (magic mismatch).
    assert!(matches!(
        codec.decode_chunk(&[0x00, 0x01, 0x02, 0x03], &mut small, &chunk_info(8), &mut tracker),
        Err(TiffError::Codec { .. })
    ));

    // Empty input cases.
    assert_eq!(
        codec
            .decode_chunk(&[], &mut [], &chunk_info(0), &mut tracker)
            .unwrap(),
        0
    );
    assert!(matches!(
        codec.decode_chunk(&[], &mut small, &chunk_info(8), &mut tracker),
        Err(TiffError::Codec { .. })
    ));

    // CompressionBombGuard pre-check.
    let mut huge = vec![0u8; 2_000_000];
    assert!(matches!(
        codec.decode_chunk(&single_frame[..10], &mut huge, &chunk_info(2_000_000), &mut tracker),
        Err(TiffError::CompressionBomb { .. })
    ));

    // Tight tracker during encode_chunk.
    let mut tiny_enc_tracker =
        AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(8));
    let mut enc_out = Vec::new();
    assert!(matches!(
        codec.encode_chunk(b"hello world", &mut enc_out, &chunk_info(11), &mut tiny_enc_tracker),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // Direct helper coverage.
    assert!(non_null_handle(null_mut::<u8>(), "zstd_null").is_err());
    assert!(check_zstd_code(usize::MAX, "synthetic_err").is_err());
}

#[test]
fn differential_vs_tiffcp_roundtrips() {
    let dir = TempDirGuard::new("zstd_diff");
    let reg = custom_zstd_registry();

    let width = 32u32;
    let height = 24u32;
    let rgb: Vec<u8> = (0..(width * height * 3))
        .map(|i| ((i * 43 + 11) % 253) as u8)
        .collect();

    // 1. Rust -> ZSTD p2 -> tiffcp -c none -> read back
    let rust_zstd = dir.path.join("rust_zstd_p2.tif");
    {
        let io = FileIo::open_str(&rust_zstd, "w").unwrap();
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
        pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_ZSTD]))
            .unwrap();
        pipe.set_field(
            TIFFTAG_PREDICTOR,
            TagValue::Short(vec![PREDICTOR_HORIZONTAL]),
        )
        .unwrap();
        pipe.set_field(TIFFTAG_ZSTD_LEVEL, TagValue::SLong(vec![6]))
            .unwrap();

        for strip in 0..3u32 {
            let s = (strip as usize) * 8 * (width as usize) * 3;
            let e = s + 8 * (width as usize) * 3;
            pipe.write_encoded_strip(strip, &rgb[s..e]).unwrap();
        }
        pipe.flush().unwrap();
    }

    let c_none = dir.path.join("c_from_rust_zstd.tif");
    assert!(Command::new("/usr/bin/tiffcp")
        .args(["-c", "none"])
        .arg(&rust_zstd)
        .arg(&c_none)
        .status()
        .unwrap()
        .success());
    {
        let io = FileIo::open_str(&c_none, "r").unwrap();
        let mut pipe = TiffPipeline::open_with_options(
            Box::new(io),
            "r",
            OpenOptions::default(),
            Arc::new(NoopDiagnosticHandler),
            reg.clone(),
        )
        .unwrap();
        assert_eq!(read_all_strips(&mut pipe, width, height, 3, 8, 8), rgb);
    }

    // 2. tiffcp -c zstd / zstd:2 / zstd:p12 -> decode in Rust
    for opt in ["zstd", "zstd:2", "zstd:p12"] {
        let c_zstd = dir.path.join(format!("c_{}.tif", opt.replace(':', "_")));
        assert!(Command::new("/usr/bin/tiffcp")
            .args(["-c", opt, "-r", "8"])
            .arg(&c_none)
            .arg(&c_zstd)
            .status()
            .unwrap()
            .success());

        let io = FileIo::open_str(&c_zstd, "r").unwrap();
        let mut pipe = TiffPipeline::open_with_options(
            Box::new(io),
            "r",
            OpenOptions::default(),
            Arc::new(NoopDiagnosticHandler),
            reg.clone(),
        )
        .unwrap();
        assert_eq!(
            read_all_strips(&mut pipe, width, height, 3, 8, 8),
            rgb,
            "mismatch for tiffcp -c {opt}"
        );
    }

    // 3. f32 predictor 3 ZSTD roundtrip vs tiffcp -c zstd:3
    let f32_bytes: Vec<u8> = (0..(16 * 16 * 3))
        .flat_map(|i| ((i as f32) * 0.25 - 4.0).to_le_bytes())
        .collect();
    let rust_f32 = dir.path.join("rust_f32_zstd_p3.tif");
    {
        let io = FileIo::open_str(&rust_f32, "w").unwrap();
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
        pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_ZSTD]))
            .unwrap();
        pipe.set_field(
            TIFFTAG_PREDICTOR,
            TagValue::Short(vec![PREDICTOR_FLOATINGPOINT]),
        )
        .unwrap();
        pipe.write_encoded_strip(0, &f32_bytes).unwrap();
        pipe.flush().unwrap();
    }

    let c_f32_none = dir.path.join("c_f32_none.tif");
    assert!(Command::new("/usr/bin/tiffcp")
        .args(["-c", "none"])
        .arg(&rust_f32)
        .arg(&c_f32_none)
        .status()
        .unwrap()
        .success());
    let c_f32_zstd = dir.path.join("c_f32_zstd_p3.tif");
    assert!(Command::new("/usr/bin/tiffcp")
        .args(["-c", "zstd:3"])
        .arg(&c_f32_none)
        .arg(&c_f32_zstd)
        .status()
        .unwrap()
        .success());
    let io = FileIo::open_str(&c_f32_zstd, "r").unwrap();
    let mut pipe = TiffPipeline::open_with_options(
        Box::new(io),
        "r",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        reg,
    )
    .unwrap();
    assert_eq!(read_all_strips(&mut pipe, 16, 16, 3, 32, 16), f32_bytes);
}
