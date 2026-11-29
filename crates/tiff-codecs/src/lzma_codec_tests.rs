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

use std::mem::{align_of, size_of};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tiff_core::alloc::{AllocTracker, OpenOptions};
use tiff_core::error::TiffError;
use tiff_core::tags::{
    COMPRESSION_LZMA, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG, PREDICTOR_FLOATINGPOINT,
    PREDICTOR_HORIZONTAL, PREDICTOR_NONE, SAMPLEFORMAT_IEEEFP, SAMPLEFORMAT_UINT,
    TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION, TIFFTAG_IMAGELENGTH, TIFFTAG_IMAGEWIDTH,
    TIFFTAG_LZMAPRESET, TIFFTAG_PHOTOMETRIC, TIFFTAG_PLANARCONFIG, TIFFTAG_PREDICTOR,
    TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLEFORMAT, TIFFTAG_SAMPLESPERPIXEL,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, NoopCodecIoContext};
use tiff_io::{FileIo, NoopDiagnosticHandler, TagValue};

use super::{
    ffi, lzma_ret_label, stream_buffer_bound, LzmaCodec, LzmaStreamGuard, LZMA_PRESET_DEFAULT,
    LZMA_PRESET_EXTREME,
};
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
    fn lzma_crc32(buf: *const u8, size: usize, crc: u32) -> u32;
}

fn dir_snapshot(predictor: u16, sample_format: u16, bps: u16) -> CodecDirSnapshot {
    CodecDirSnapshot {
        width: 16,
        length: 16,
        bits_per_sample: bps,
        samples_per_pixel: 3,
        sample_format,
        compression: COMPRESSION_LZMA,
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

fn custom_lzma_registry() -> CodecRegistry {
    let reg = CodecRegistry::new();
    reg.register_codec(Box::new(LzmaCodec::new()));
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

/// Builds a valid `.xz` stream header + block header declaring a 256 MiB LZMA2 dictionary
/// (`props = 0x24`, i.e., dict_size = 2^28 = 256 MiB > DEFAULT_DECODE_MEMLIMIT 128 MiB).
fn build_xz_256mib_dict_header() -> Vec<u8> {
    let mut out = Vec::with_capacity(24);
    // Stream Header: magic(6) + flags(2, CHECK_NONE=0) + crc32(flags)(4)
    out.extend_from_slice(&[0xFD, 0x37, 0x7A, 0x58, 0x5A, 0x00, 0x00, 0x00]);
    // SAFETY: slice `[6..8]` is 2 valid bytes.
    let hdr_crc = unsafe { lzma_crc32(out[6..8].as_ptr(), 2, 0) };
    out.extend_from_slice(&hdr_crc.to_le_bytes());

    // Block Header (12 bytes):
    // byte 0: encoded size = (12/4 - 1) = 2
    // byte 1: flags = 0x00 (1 filter, no compressed/uncompressed sizes)
    // bytes 2..=4: LZMA2 filter id (0x21), prop len (0x01), props (0x24 => 256 MiB)
    // bytes 5..=7: 0 padding
    // bytes 8..=11: crc32 over bytes 0..=7
    let bh = [0x02u8, 0x00, 0x21, 0x01, 0x24, 0x00, 0x00, 0x00];
    out.extend_from_slice(&bh);
    // SAFETY: `bh` has 8 valid bytes.
    let bh_crc = unsafe { lzma_crc32(bh.as_ptr(), bh.len(), 0) };
    out.extend_from_slice(&bh_crc.to_le_bytes());
    out
}

#[test]
fn version_layout_tags_and_predictors() {
    assert!(LzmaCodec::library_version_number() >= 50_000_000);
    assert!(LzmaCodec::library_version_string().contains('.'));
    assert_eq!(size_of::<ffi::LzmaStream>(), 136);
    assert_eq!(align_of::<ffi::LzmaStream>(), 8);

    let mut codec = LzmaCodec::default();
    assert_eq!(codec.scheme(), COMPRESSION_LZMA);
    assert_eq!(codec.name(), "LZMA");
    assert!(codec.supports_predictor());
    assert!(!codec.codec_fields().is_empty());
    assert_eq!(codec.preset(), LZMA_PRESET_DEFAULT);
    codec.set_max_ratio(50_000);

    // Valid presets including extreme flag bit as I32/U32/U16
    assert!(codec
        .vset_field(TIFFTAG_LZMAPRESET, CodecFieldVal::U16(0))
        .unwrap());
    assert!(codec
        .vset_field(TIFFTAG_LZMAPRESET, CodecFieldVal::U32(9 | LZMA_PRESET_EXTREME))
        .unwrap());
    assert_eq!(codec.preset(), 9 | LZMA_PRESET_EXTREME);
    assert!(codec
        .vset_field(
            TIFFTAG_LZMAPRESET,
            CodecFieldVal::I32((6 | LZMA_PRESET_EXTREME) as i32)
        )
        .unwrap());
    assert_eq!(
        codec.vget_field(TIFFTAG_LZMAPRESET),
        Some(CodecFieldVal::I32((6 | LZMA_PRESET_EXTREME) as i32))
    );

    // Invalid presets
    for bad in [
        CodecFieldVal::I32(10),
        CodecFieldVal::I32(-1),
        CodecFieldVal::U32(1 << 20),
        CodecFieldVal::F64(6.0),
    ] {
        assert!(matches!(
            codec.vset_field(TIFFTAG_LZMAPRESET, bad),
            Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_LZMAPRESET,
                ..
            })
        ));
    }

    // Predictor set/get
    assert!(codec
        .vset_field(
            TIFFTAG_PREDICTOR,
            CodecFieldVal::U16(PREDICTOR_HORIZONTAL)
        )
        .unwrap());
    assert!(codec
        .vset_field(TIFFTAG_PREDICTOR, CodecFieldVal::U32(PREDICTOR_NONE as u32))
        .unwrap());
    assert_eq!(
        codec.vget_field(TIFFTAG_PREDICTOR),
        Some(CodecFieldVal::U16(PREDICTOR_NONE))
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

    // Clone, Debug, setup, pre, cleanup
    let mut cloned = codec.clone();
    assert!(format!("{cloned:?}").contains("LzmaCodec"));
    let boxed = cloned.clone_codec();
    assert_eq!(boxed.scheme(), COMPRESSION_LZMA);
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
    cloned.cleanup();
}

#[test]
fn roundtrip_presets_uniform_memlimit_and_errors() {
    let payload: Vec<u8> = (0..16384u32)
        .map(|i| ((i * 59) ^ (i >> 6)) as u8)
        .collect();
    let mut tracker = tracker_unlimited();
    let mut enc = LzmaCodec::new();
    let mut dec = LzmaCodec::new();

    for preset in [0u32, 6, 9, 9 | LZMA_PRESET_EXTREME] {
        enc.vset_field(TIFFTAG_LZMAPRESET, CodecFieldVal::U32(preset))
            .unwrap();
        let mut compressed = vec![0x99; 2];
        enc.encode_chunk(&payload, &mut compressed, &chunk_info(payload.len()), &mut tracker)
            .unwrap();
        assert_eq!(&compressed[..2], &[0x99, 0x99]);
        let compressed = &compressed[2..];
        // Verify single .xz stream magic `FD 37 7A 58 5A 00` and CHECK_NONE (`0x00, 0x00`).
        assert_eq!(
            &compressed[..8],
            &[0xFD, 0x37, 0x7A, 0x58, 0x5A, 0x00, 0x00, 0x00]
        );
        let mut out = vec![0u8; payload.len()];
        let n = dec
            .decode_chunk(compressed, &mut out, &chunk_info(payload.len()), &mut tracker)
            .unwrap();
        assert_eq!(n, payload.len());
        assert_eq!(out, payload);
    }

    // Uniform 256 KiB strip roundtrip.
    let zeros = vec![0u8; 256 * 1024];
    enc.vset_field(TIFFTAG_LZMAPRESET, CodecFieldVal::U32(6)).unwrap();
    let mut zcomp = Vec::new();
    enc.encode_chunk(&zeros, &mut zcomp, &chunk_info(zeros.len()), &mut tracker)
        .unwrap();
    assert!(zcomp.len() < 1024, "zcomp unexpectedly large: {}", zcomp.len());
    let mut zout = vec![0x55u8; zeros.len()];
    let zn = dec
        .decode_chunk(&zcomp, &mut zout, &chunk_info(zeros.len()), &mut tracker)
        .unwrap();
    assert_eq!(zn, zeros.len());
    assert_eq!(zout, zeros);

    // Preset 6 compressed stream needs ~8.45 MiB decoder state; tight single and cumulated limits reject it!
    let mut compressed_p6 = Vec::new();
    enc.encode_chunk(&payload, &mut compressed_p6, &chunk_info(payload.len()), &mut tracker)
        .unwrap();
    let mut tight_single =
        AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(512 * 1024));
    let mut out_tight = vec![0u8; payload.len()];
    assert!(matches!(
        dec.decode_chunk(
            &compressed_p6,
            &mut out_tight,
            &chunk_info(payload.len()),
            &mut tight_single
        ),
        Err(TiffError::AllocationLimitExceeded {
            cumulated: false,
            ..
        })
    ));

    let mut tight_cum =
        AllocTracker::new(&OpenOptions::new().with_max_cumulated_mem_alloc(512 * 1024));
    assert!(matches!(
        dec.decode_chunk(
            &compressed_p6,
            &mut out_tight,
            &chunk_info(payload.len()),
            &mut tight_cum
        ),
        Err(TiffError::AllocationLimitExceeded {
            cumulated: true,
            ..
        })
    ));

    // Remaining cumulated == 0 rejected upfront before calling liblzma.
    let mut exhausted = AllocTracker::new(&OpenOptions::new().with_max_cumulated_mem_alloc(64));
    let buf = exhausted.alloc_bytes(64, "fill").unwrap();
    assert!(matches!(
        dec.decode_chunk(
            &compressed_p6,
            &mut out_tight,
            &chunk_info(payload.len()),
            &mut exhausted
        ),
        Err(TiffError::AllocationLimitExceeded {
            cumulated: true,
            ..
        })
    ));
    exhausted.free_vec_bytes(buf);

    // Unlimited tracker still enforces DEFAULT_DECODE_MEMLIMIT (128 MiB) on forged 256 MiB dict!
    let big_dict_hdr = build_xz_256mib_dict_header();
    let err_default_limit = dec
        .decode_chunk(&big_dict_hdr, &mut out_tight, &chunk_info(payload.len()), &mut tracker)
        .unwrap_err();
    assert!(matches!(err_default_limit, TiffError::Codec { .. }));

    // Output buffer smaller than stream content hits LZMA_OK -> Codec error.
    let mut small = vec![0u8; 512];
    assert!(matches!(
        dec.decode_chunk(&compressed_p6, &mut small, &chunk_info(512), &mut tracker),
        Err(TiffError::Codec { .. })
    ));

    // Corrupt / truncated stream -> Codec error (including LZMA_DATA_ERROR / LZMA_FORMAT_ERROR).
    let mut corrupt = compressed_p6.clone();
    let mid = corrupt.len() / 2;
    corrupt[mid] ^= 0xFF;
    assert!(matches!(
        dec.decode_chunk(&corrupt, &mut out_tight, &chunk_info(payload.len()), &mut tracker),
        Err(TiffError::Codec { .. })
    ));
    assert!(matches!(
        dec.decode_chunk(&compressed_p6[..16], &mut out_tight, &chunk_info(payload.len()), &mut tracker),
        Err(TiffError::Codec { .. })
    ));
    assert!(matches!(
        dec.decode_chunk(&[0x00u8; 16], &mut small, &chunk_info(512), &mut tracker),
        Err(TiffError::Codec { .. })
    ));

    // Empty input cases.
    assert_eq!(
        dec.decode_chunk(&[], &mut [], &chunk_info(0), &mut tracker)
            .unwrap(),
        0
    );
    assert!(matches!(
        dec.decode_chunk(&[], &mut small, &chunk_info(512), &mut tracker),
        Err(TiffError::Codec { .. })
    ));

    // CompressionBombGuard pre-check, capacity mismatch, and post-decode ratio check.
    let mut huge = vec![0u8; 2_000_000];
    assert!(matches!(
        dec.decode_chunk(&compressed_p6[..12], &mut huge, &chunk_info(2_000_000), &mut tracker),
        Err(TiffError::CompressionBomb { .. })
    ));
    assert!(matches!(
        dec.decode_chunk(&compressed_p6, &mut small, &chunk_info(1024), &mut tracker),
        Err(TiffError::Codec { .. })
    ));
    dec.set_max_ratio(2);
    let bomb_res = dec.decode_chunk(&zcomp, &mut zout, &chunk_info(0), &mut tracker);
    assert!(
        matches!(bomb_res, Err(TiffError::CompressionBomb { .. })),
        "expected CompressionBomb, got {bomb_res:?}"
    );
    dec.set_max_ratio(100_000);

    // Tight tracker during encode_chunk.
    let mut tiny_enc = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(8));
    let mut enc_out = Vec::new();
    assert!(matches!(
        enc.encode_chunk(b"hello lzma", &mut enc_out, &chunk_info(10), &mut tiny_enc),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // Direct helper error paths & labels coverage.
    assert!(stream_buffer_bound(usize::MAX).is_err());
    for code in 0..=15 {
        assert!(!lzma_ret_label(code).is_empty());
    }
    let mut guard = LzmaStreamGuard::new();
    assert!(guard.init_easy_encoder(99).is_err());
    assert!(guard.init_stream_decoder(1024, 0xFFFF).is_err());
    let mut enc_guard = LzmaStreamGuard::new();
    enc_guard.init_easy_encoder(0).unwrap();
    let mut tiny_buf = [0u8; 2];
    assert!(enc_guard.finish_encode(b"too short output", &mut tiny_buf).is_err());
    assert!(super::encode_with_guard(99, b"x", &mut [0u8; 64]).is_err());
    assert!(super::encode_with_guard(0, b"too short output", &mut tiny_buf).is_err());
}

#[test]
fn differential_vs_tiffcp_roundtrips() {
    let dir = TempDirGuard::new("lzma_diff");
    let reg = custom_lzma_registry();

    let width = 32u32;
    let height = 24u32;
    let rgb: Vec<u8> = (0..(width * height * 3))
        .map(|i| ((i * 53 + 17) % 249) as u8)
        .collect();

    // 1. Rust -> LZMA p2 -> tiffcp -c none -> verify!
    let rust_lzma = dir.path.join("rust_lzma_p2.tif");
    {
        let io = FileIo::open_str(&rust_lzma, "w").unwrap();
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
        pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZMA]))
            .unwrap();
        pipe.set_field(
            TIFFTAG_PREDICTOR,
            TagValue::Short(vec![PREDICTOR_HORIZONTAL]),
        )
        .unwrap();
        pipe.set_field(TIFFTAG_LZMAPRESET, TagValue::SLong(vec![6]))
            .unwrap();

        for strip in 0..3u32 {
            let s = (strip as usize) * 8 * (width as usize) * 3;
            let e = s + 8 * (width as usize) * 3;
            pipe.write_encoded_strip(strip, &rgb[s..e]).unwrap();
        }
        pipe.flush().unwrap();
    }

    let c_none = dir.path.join("c_from_rust_lzma.tif");
    assert!(Command::new("/usr/bin/tiffcp")
        .args(["-c", "none"])
        .arg(&rust_lzma)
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

    // 2. tiffcp -c lzma / lzma:2 / lzma:p1 -> decode in Rust
    for opt in ["lzma", "lzma:2", "lzma:p1"] {
        let c_lzma = dir.path.join(format!("c_{}.tif", opt.replace(':', "_")));
        assert!(Command::new("/usr/bin/tiffcp")
            .args(["-c", opt, "-r", "8"])
            .arg(&c_none)
            .arg(&c_lzma)
            .status()
            .unwrap()
            .success());

        let io = FileIo::open_str(&c_lzma, "r").unwrap();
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

    // 3. f32 predictor 3 LZMA roundtrip vs tiffcp -c lzma:3
    let f32_bytes: Vec<u8> = (0..(16 * 16 * 3))
        .flat_map(|i| ((i as f32) * 0.5 + 2.25).to_le_bytes())
        .collect();
    let rust_f32 = dir.path.join("rust_f32_lzma_p3.tif");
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
        pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZMA]))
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
    let c_f32_lzma = dir.path.join("c_f32_lzma_p3.tif");
    assert!(Command::new("/usr/bin/tiffcp")
        .args(["-c", "lzma:3"])
        .arg(&c_f32_none)
        .arg(&c_f32_lzma)
        .status()
        .unwrap()
        .success());
    let io = FileIo::open_str(&c_f32_lzma, "r").unwrap();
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
