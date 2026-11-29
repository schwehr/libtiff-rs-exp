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
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};

use tiff_core::alloc::OpenOptions;
use tiff_core::tags::{
    COMPRESSION_WEBP, EXTRASAMPLE_UNASSALPHA, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG,
    PLANARCONFIG_SEPARATE, SAMPLEFORMAT_INT, SAMPLEFORMAT_UINT, TIFFTAG_EXTRASAMPLES,
    TIFFTAG_IMAGELENGTH, TIFFTAG_IMAGEWIDTH, TIFFTAG_WEBP_LEVEL, TIFFTAG_WEBP_LOSSLESS,
    TIFFTAG_WEBP_LOSSLESS_EXACT,
};
use tiff_io::codec_hooks::NoopCodecIoContext;
use tiff_io::stream::{FileIo, MemoryIo};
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
            "libtiff_rs_webp_{prefix}_{}_{}",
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

fn make_rgb_pattern(w: u32, h: u32, spp: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity((w as usize) * (h as usize) * usize::from(spp));
    for y in 0..h {
        for x in 0..w {
            out.push(((x * 29 + y * 13) & 0xff) as u8);
            out.push(((x * 11 + y * 37) & 0xff) as u8);
            out.push(((x * 43 + y * 7) & 0xff) as u8);
            if spp == 4 {
                // Include zero-alpha pixels with non-zero RGB to exercise exact lossless preservation.
                let a = if (x + y) % 5 == 0 {
                    0
                } else {
                    ((x * 19 + y * 23) | 1) as u8
                };
                out.push(a);
            }
        }
    }
    out
}

fn make_chunk(w: u32, h: u32, spp: u16) -> ChunkInfo {
    let row_bytes = u64::from(w) * u64::from(spp);
    ChunkInfo {
        width: w,
        rows: h,
        row_bytes,
        expected_decoded_bytes: (row_bytes as usize) * (h as usize),
        bits_per_sample: 8,
        samples_per_pixel: spp,
        planar_config: PLANARCONFIG_CONTIG,
        photometric: PHOTOMETRIC_RGB,
        sample_format: SAMPLEFORMAT_UINT,
        ..Default::default()
    }
}

#[test]
fn test_webp_config_and_vset_vget() {
    let (enc_v, dec_v) = libwebp_versions();
    assert!(enc_v > 0);
    assert!(dec_v > 0);

    let mut cfg = WebpConfig::default();
    assert_eq!(cfg.level, 75);
    assert!(!cfg.lossless);
    assert!(cfg.lossless_exact);
    assert_eq!(cfg.vget_field(TIFFTAG_WEBP_LEVEL), Some(CodecFieldVal::I32(75)));
    assert_eq!(
        cfg.vget_field(TIFFTAG_WEBP_LOSSLESS),
        Some(CodecFieldVal::I32(0))
    );
    assert_eq!(
        cfg.vget_field(TIFFTAG_WEBP_LOSSLESS_EXACT),
        Some(CodecFieldVal::I32(1))
    );
    assert_eq!(cfg.vget_field(12345), None);

    assert!(cfg.vset_field(TIFFTAG_WEBP_LEVEL, &CodecFieldVal::I32(90)).unwrap());
    assert!(cfg.vset_field(TIFFTAG_WEBP_LEVEL, &CodecFieldVal::U32(50)).unwrap());
    assert!(cfg.vset_field(TIFFTAG_WEBP_LOSSLESS, &CodecFieldVal::I32(1)).unwrap());
    assert!(cfg
        .vset_field(TIFFTAG_WEBP_LOSSLESS_EXACT, &CodecFieldVal::U32(0))
        .unwrap());
    assert!(!cfg.vset_field(12345, &CodecFieldVal::I32(0)).unwrap());
    assert_eq!(cfg.level, 50);
    assert!(cfg.lossless);
    assert!(!cfg.lossless_exact);

    // Invalid tag types and bounds.
    assert!(matches!(
        cfg.vset_field(TIFFTAG_WEBP_LEVEL, &CodecFieldVal::F64(50.0)),
        Err(TiffError::InvalidTagValue { .. })
    ));
    assert!(matches!(
        cfg.vset_field(TIFFTAG_WEBP_LEVEL, &CodecFieldVal::I32(-1)),
        Err(TiffError::InvalidTagValue { .. })
    ));
    assert!(matches!(
        cfg.vset_field(TIFFTAG_WEBP_LEVEL, &CodecFieldVal::I32(101)),
        Err(TiffError::InvalidTagValue { .. })
    ));
    assert!(matches!(
        cfg.vset_field(TIFFTAG_WEBP_LEVEL, &CodecFieldVal::U32(u32::MAX)),
        Err(TiffError::InvalidTagValue { .. })
    ));
    assert!(matches!(
        cfg.vset_field(TIFFTAG_WEBP_LOSSLESS, &CodecFieldVal::F64(1.0)),
        Err(TiffError::InvalidTagValue { .. })
    ));
    assert!(matches!(
        cfg.vset_field(TIFFTAG_WEBP_LOSSLESS, &CodecFieldVal::I32(2)),
        Err(TiffError::InvalidTagValue { .. })
    ));
    assert!(matches!(
        cfg.vset_field(TIFFTAG_WEBP_LOSSLESS_EXACT, &CodecFieldVal::U32(2)),
        Err(TiffError::InvalidTagValue { .. })
    ));

    let bad_cfg = WebpConfig::new().with_level(150);
    assert!(bad_cfg.validate().is_err());

    // Direct custom writer callback defensive guards (null picture, null custom_ptr, zero size,
    // null data, and prior error).
    let mut cb_out = Vec::new();
    let mut cb_tracker = AllocTracker::default();
    let mut pic_uninit = MaybeUninit::<WebPPicture>::zeroed();
    // SAFETY: `pic_uninit` is valid writable storage for `WebPPictureInitInternal`.
    let pic_ok = unsafe { WebPPictureInitInternal(pic_uninit.as_mut_ptr(), WEBP_ENCODER_ABI_VERSION) };
    assert_ne!(pic_ok, 0);
    // SAFETY: `WebPPictureInitInternal` initialized `pic_uninit`.
    let mut pic = WebpPictureGuard(unsafe { pic_uninit.assume_init() });
    // SAFETY: Calling `webp_vec_writer` with null pointers exercises defensive error paths.
    unsafe {
        assert_eq!(webp_vec_writer(ptr::null(), 4, ptr::null()), 0);
        assert_eq!(webp_vec_writer(ptr::null(), 4, &pic.0), 0);
    }
    let mut writer_ctx = WebpVecWriter {
        out: &mut cb_out,
        tracker: &mut cb_tracker,
        reserved_bytes: 0,
        err: None,
    };
    pic.0.custom_ptr = (&mut writer_ctx as *mut WebpVecWriter<'_>).cast::<c_void>();
    let dummy = 42_u8;
    // SAFETY: `pic.0.custom_ptr` points to live `writer_ctx`; exercises zero size, null data, and prior err.
    unsafe {
        assert_eq!(webp_vec_writer(&dummy, 0, &pic.0), 1);
        assert_eq!(webp_vec_writer(ptr::null(), 4, &pic.0), 0);
        assert!(writer_ctx.err.is_some());
        assert_eq!(webp_vec_writer(&dummy, 1, &pic.0), 0);
    }
    assert!(cb_out.is_empty());
}

fn assert_rmse_bounded(expected: &[u8], actual: &[u8], max_rmse: f64) {
    assert_eq!(expected.len(), actual.len());
    let sum_sq: f64 = expected
        .iter()
        .zip(actual.iter())
        .map(|(&a, &b)| {
            let d = f64::from(a) - f64::from(b);
            d * d
        })
        .sum();
    let rmse = (sum_sq / (expected.len() as f64)).sqrt();
    assert!(rmse <= max_rmse, "RMSE {rmse:.2} exceeded {max_rmse}");
}

#[test]
fn test_webp_roundtrips_lossy_and_lossless_rgb_rgba() {
    let mut tracker = AllocTracker::default();
    for spp in [3_u16, 4_u16] {
        let pixels = make_rgb_pattern(16, 16, spp);

        // Lossy encode & decode with bounded RMSE.
        let mut enc_lossy = Vec::new();
        let cfg_lossy = WebpConfig::new().with_level(85).with_lossless(false);
        encode_webp(&pixels, &mut enc_lossy, 16, 16, spp, &cfg_lossy, &mut tracker).unwrap();
        assert!(enc_lossy.starts_with(b"RIFF"));
        let mut out_lossy = vec![0_u8; pixels.len()];
        let n = decode_webp(
            &enc_lossy,
            &mut out_lossy,
            16,
            16,
            spp,
            &cfg_lossy,
            &mut tracker,
        )
        .unwrap();
        assert_eq!(n, pixels.len());
        assert_rmse_bounded(&pixels, &out_lossy, 45.0);

        // Smooth RGB/RGBA gradient achieves tight lossy RMSE under WebP quality 85.
        let mut smooth = Vec::with_capacity(32 * 32 * usize::from(spp));
        for y in 0..32_u32 {
            for x in 0..32_u32 {
                smooth.push((x * 8) as u8);
                smooth.push((y * 8) as u8);
                smooth.push(((x + y) * 4) as u8);
                if spp == 4 {
                    smooth.push(255);
                }
            }
        }
        let mut enc_smooth = Vec::new();
        encode_webp(&smooth, &mut enc_smooth, 32, 32, spp, &cfg_lossy, &mut tracker).unwrap();
        let mut dec_smooth = vec![0_u8; smooth.len()];
        decode_webp(&enc_smooth, &mut dec_smooth, 32, 32, spp, &cfg_lossy, &mut tracker).unwrap();
        assert_rmse_bounded(&smooth, &dec_smooth, 10.0);

        // Lossless exact (default exact=true) roundtrips pixel-for-pixel including zero-alpha RGB.
        let mut enc_ll = Vec::new();
        let cfg_ll = WebpConfig::new().with_level(80).with_lossless(true);
        encode_webp(&pixels, &mut enc_ll, 16, 16, spp, &cfg_ll, &mut tracker).unwrap();
        let mut out_ll = vec![0_u8; pixels.len()];
        let n_ll = decode_webp(&enc_ll, &mut out_ll, 16, 16, spp, &cfg_ll, &mut tracker).unwrap();
        assert_eq!(n_ll, pixels.len());
        assert_eq!(out_ll, pixels);
    }

    // Verify `TIFFTAG_WEBP_LEVEL` takes effect in lossless mode (RGB & RGBA).
    for spp in [3_u16, 4_u16] {
        let mut pat = Vec::with_capacity(64 * 64 * usize::from(spp));
        for y in 0..64_u32 {
            for x in 0..64_u32 {
                let v = ((x.wrapping_mul(x) ^ y.wrapping_mul(17)) & 0xff) as u8;
                pat.push(v);
                pat.push(v.wrapping_add(((x * 7 + y * 13) & 0xff) as u8));
                pat.push(v.wrapping_mul(3));
                if spp == 4 {
                    pat.push(if (x + y) % 4 == 0 { 0 } else { 255 });
                }
            }
        }
        let mut enc_fast = Vec::new();
        let mut enc_best = Vec::new();
        let cfg_fast = WebpConfig::new().with_lossless(true).with_level(0);
        let cfg_best = WebpConfig::new().with_lossless(true).with_level(100);
        encode_webp(&pat, &mut enc_fast, 64, 64, spp, &cfg_fast, &mut tracker).unwrap();
        encode_webp(&pat, &mut enc_best, 64, 64, spp, &cfg_best, &mut tracker).unwrap();
        assert_ne!(enc_fast, enc_best);
        assert!(enc_best.len() < enc_fast.len());
        let mut dec_fast = vec![0_u8; pat.len()];
        let mut dec_best = vec![0_u8; pat.len()];
        decode_webp(&enc_fast, &mut dec_fast, 64, 64, spp, &cfg_fast, &mut tracker).unwrap();
        decode_webp(&enc_best, &mut dec_best, 64, 64, spp, &cfg_best, &mut tracker).unwrap();
        assert_eq!(dec_fast, pat);
        assert_eq!(dec_best, pat);
    }

    // Lossless RGBA with exact=false exercises WebPEncodeLosslessRGBA branch cleanly.
    let rgba = make_rgb_pattern(12, 10, 4);
    let mut enc_nonexact = Vec::new();
    let cfg_nonexact = WebpConfig::new().with_lossless(true).with_lossless_exact(false);
    encode_webp(
        &rgba,
        &mut enc_nonexact,
        12,
        10,
        4,
        &cfg_nonexact,
        &mut tracker,
    )
    .unwrap();
    let mut out_nonexact = vec![0_u8; rgba.len()];
    let n = decode_webp(
        &enc_nonexact,
        &mut out_nonexact,
        12,
        10,
        4,
        &cfg_nonexact,
        &mut tracker,
    )
    .unwrap();
    assert_eq!(n, rgba.len());
    for (p_in, p_out) in rgba.chunks_exact(4).zip(out_nonexact.chunks_exact(4)) {
        assert_eq!(p_out[3], p_in[3]);
        if p_in[3] != 0 {
            assert_eq!(p_out, p_in);
        }
    }
}

#[test]
fn test_webp_codec_trait_hooks_and_validation_errors() {
    let mut codec = WebpCodec::with_config(WebpConfig::new().with_level(60));
    assert_eq!(codec.scheme(), COMPRESSION_WEBP);
    assert_eq!(codec.name(), "WEBP");
    assert_eq!(codec.config().level, 60);
    assert!(!codec.codec_fields().is_empty());

    let mut io = NoopCodecIoContext::new();
    let mut dir = CodecDirSnapshot {
        compression: COMPRESSION_WEBP,
        width: 8,
        length: 8,
        bits_per_sample: 8,
        samples_per_pixel: 3,
        planar_config: PLANARCONFIG_CONTIG,
        photometric: PHOTOMETRIC_RGB,
        sample_format: SAMPLEFORMAT_UINT,
        ..Default::default()
    };
    assert_eq!(codec.max_compression_ratio(&dir), 78_146);
    dir.samples_per_pixel = 4;
    assert_eq!(codec.max_compression_ratio(&dir), 104_194);
    dir.samples_per_pixel = 3;
    codec.setup_decode(&dir, &mut io).unwrap();
    codec.setup_encode(&dir).unwrap();
    codec.pre_decode(0, &dir).unwrap();
    codec.pre_encode(0, &dir).unwrap();

    // Directory validation rejections.
    dir.bits_per_sample = 16;
    assert!(codec.setup_decode(&dir, &mut io).is_err());
    dir.bits_per_sample = 8;
    dir.sample_format = SAMPLEFORMAT_INT;
    assert!(codec.setup_encode(&dir).is_err());
    dir.sample_format = SAMPLEFORMAT_UINT;
    dir.planar_config = PLANARCONFIG_SEPARATE;
    assert!(codec.pre_decode(0, &dir).is_err());
    dir.planar_config = PLANARCONFIG_CONTIG;
    dir.samples_per_pixel = 1;
    assert!(codec.pre_encode(0, &dir).is_err());

    // vset/vget/cleanup/clone.
    assert!(codec
        .vset_field(TIFFTAG_WEBP_LOSSLESS, CodecFieldVal::I32(1))
        .unwrap());
    assert_eq!(
        codec.vget_field(TIFFTAG_WEBP_LOSSLESS),
        Some(CodecFieldVal::I32(1))
    );
    codec.set_max_ratio(50);
    let mut cloned = codec.clone_codec();
    assert_eq!(cloned.scheme(), COMPRESSION_WEBP);
    codec.cleanup();
    assert_eq!(codec.config().level, 75);
    assert!(!codec.config().lossless);
    assert_eq!(codec.config().max_ratio, 50);

    // Chunk encode/decode through CompressionCodec trait.
    let chunk = make_chunk(8, 8, 3);
    let pixels = make_rgb_pattern(8, 8, 3);
    let mut tracker = AllocTracker::default();
    let mut compressed = Vec::new();
    cloned
        .encode_chunk(&pixels, &mut compressed, &chunk, &mut tracker)
        .unwrap();
    let mut decoded = vec![0_u8; chunk.expected_decoded_bytes];
    assert_eq!(
        cloned
            .decode_chunk(&compressed, &mut decoded, &chunk, &mut tracker)
            .unwrap(),
        chunk.expected_decoded_bytes
    );
    assert_eq!(decoded, pixels);

    // Bad ChunkInfo validation errors.
    let mut bad_chunk = chunk.clone();
    bad_chunk.bits_per_sample = 16;
    assert!(codec
        .encode_chunk(&pixels, &mut compressed, &bad_chunk, &mut tracker)
        .is_err());
    bad_chunk.bits_per_sample = 8;
    bad_chunk.sample_format = SAMPLEFORMAT_INT;
    assert!(codec
        .encode_chunk(&pixels, &mut compressed, &bad_chunk, &mut tracker)
        .is_err());
    bad_chunk.sample_format = SAMPLEFORMAT_UINT;
    bad_chunk.planar_config = PLANARCONFIG_SEPARATE;
    assert!(codec
        .encode_chunk(&pixels, &mut compressed, &bad_chunk, &mut tracker)
        .is_err());
    bad_chunk.planar_config = PLANARCONFIG_CONTIG;
    bad_chunk.samples_per_pixel = 1;
    assert!(codec
        .encode_chunk(&pixels, &mut compressed, &bad_chunk, &mut tracker)
        .is_err());
    bad_chunk.samples_per_pixel = 3;
    bad_chunk.width = 0;
    assert!(codec
        .encode_chunk(&pixels, &mut compressed, &bad_chunk, &mut tracker)
        .is_err());
    bad_chunk.width = WEBP_MAX_DIMENSION + 1;
    assert!(codec
        .encode_chunk(&pixels, &mut compressed, &bad_chunk, &mut tracker)
        .is_err());
    bad_chunk.width = 8;
    bad_chunk.expected_decoded_bytes = 10;
    assert!(codec
        .decode_chunk(&compressed, &mut decoded, &bad_chunk, &mut tracker)
        .is_err());
    bad_chunk.width = 0;
    assert!(codec
        .decode_chunk(&compressed, &mut decoded, &bad_chunk, &mut tracker)
        .is_err());
    assert!(codec
        .decode_chunk(&compressed, &mut decoded[..4], &chunk, &mut tracker)
        .is_err());
}

#[test]
fn test_webp_security_guards_mismatches_and_corrupt_streams() {
    let mut tracker = AllocTracker::default();
    let cfg = WebpConfig::new().with_lossless(true);
    let pixels = make_rgb_pattern(32, 32, 3);
    let mut compressed = Vec::new();
    encode_webp(&pixels, &mut compressed, 32, 32, 3, &cfg, &mut tracker).unwrap();

    // Config & dimension errors directly via encode_webp / decode_webp.
    let bad_cfg = WebpConfig::new().with_level(200);
    assert!(encode_webp(&pixels, &mut Vec::new(), 32, 32, 3, &bad_cfg, &mut tracker).is_err());
    assert!(encode_webp(&pixels, &mut Vec::new(), 0, 32, 3, &cfg, &mut tracker).is_err());
    assert!(decode_webp(&compressed, &mut [0_u8; 32], 0, 32, 3, &cfg, &mut tracker).is_err());

    // Input/output buffer too small.
    assert!(encode_webp(
        &pixels[..10],
        &mut Vec::new(),
        32,
        32,
        3,
        &cfg,
        &mut tracker
    )
    .is_err());
    let mut small_out = vec![0_u8; 10];
    assert!(decode_webp(&compressed, &mut small_out, 32, 32, 3, &cfg, &mut tracker).is_err());

    // Empty / invalid WebP header / truncated payload.
    let mut out = vec![0_u8; pixels.len()];
    assert!(decode_webp(&[], &mut out, 32, 32, 3, &cfg, &mut tracker).is_err());
    assert!(decode_webp(b"NOT_WEBP", &mut out, 32, 32, 3, &cfg, &mut tracker).is_err());
    assert!(decode_webp(&compressed[..12], &mut out, 32, 32, 3, &cfg, &mut tracker).is_err());

    // Header valid (`WebPGetInfo` succeeds), bitstream body truncated -> `WebPDecodeInto` fails cleanly.
    let trunc_len = (compressed.len() / 2).max(24);
    assert!(decode_webp(
        &compressed[..trunc_len],
        &mut out,
        32,
        32,
        3,
        &cfg,
        &mut tracker
    )
    .is_err());

    // Width/height mismatch caught by WebPGetFeaturesInternal before decoding.
    let mut mismatch_out = vec![0_u8; 16 * 32 * 3];
    let err_dim = decode_webp(&compressed, &mut mismatch_out, 16, 32, 3, &cfg, &mut tracker)
        .unwrap_err();
    assert!(format!("{err_dim}").contains("dimension mismatch"));

    // Reject decoding an alpha WebP stream into a 3-sample target.
    let rgba_alpha = make_rgb_pattern(16, 16, 4);
    let mut enc_alpha = Vec::new();
    encode_webp(&rgba_alpha, &mut enc_alpha, 16, 16, 4, &cfg, &mut tracker).unwrap();
    let mut rgb_out = vec![0_u8; 16 * 16 * 3];
    let err_alpha = decode_webp(&enc_alpha, &mut rgb_out, 16, 16, 3, &cfg, &mut tracker).unwrap_err();
    assert!(format!("{err_alpha}").contains("alpha channel"));

    // CompressionBombGuard via max_ratio.
    let bomb_ratio_cfg = WebpConfig::new().with_max_ratio(2);
    let err_ratio =
        decode_webp(&compressed, &mut out, 32, 32, 3, &bomb_ratio_cfg, &mut tracker).unwrap_err();
    assert!(matches!(err_ratio, TiffError::CompressionBomb { .. }));

    // CompressionBombGuard via max_decoded_bytes and AllocTracker::max_single.
    let bomb_abs_cfg = WebpConfig::new().with_max_decoded_bytes(128);
    let err_abs =
        decode_webp(&compressed, &mut out, 32, 32, 3, &bomb_abs_cfg, &mut tracker).unwrap_err();
    assert!(matches!(err_abs, TiffError::CompressionBomb { .. }));

    let opts_small = OpenOptions::new().with_max_single_mem_alloc(128);
    let mut lim_tracker = AllocTracker::new(&opts_small);
    let err_single = decode_webp(&compressed, &mut out, 32, 32, 3, &cfg, &mut lim_tracker)
        .unwrap_err();
    assert!(matches!(err_single, TiffError::CompressionBomb { .. }));

    let opts_both = OpenOptions::new().with_max_single_mem_alloc(256);
    let mut both_tracker = AllocTracker::new(&opts_both);
    assert!(matches!(
        decode_webp(&compressed, &mut out, 32, 32, 3, &bomb_abs_cfg, &mut both_tracker),
        Err(TiffError::CompressionBomb { limit: 128, .. })
    ));

    // AllocTracker cumulated check in decode_webp and limits during encode reservation (lossy + lossless exact RGBA).
    let opts_cum = OpenOptions::new().with_max_cumulated_mem_alloc(16);
    let mut cum_tracker = AllocTracker::new(&opts_cum);
    assert!(matches!(
        decode_webp(&compressed, &mut out, 32, 32, 3, &cfg, &mut cum_tracker),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    let opts_enc = OpenOptions::new().with_max_single_mem_alloc(4);
    let mut enc_tracker = AllocTracker::new(&opts_enc);
    assert!(matches!(
        encode_webp(&pixels, &mut Vec::new(), 32, 32, 3, &cfg, &mut enc_tracker),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    let mut non_empty_out = vec![1_u8, 2, 3];
    assert!(matches!(
        encode_webp(&pixels, &mut non_empty_out, 32, 32, 3, &cfg, &mut enc_tracker),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert_eq!(non_empty_out, vec![1, 2, 3]);
    let rgba_small = make_rgb_pattern(8, 8, 4);
    assert!(matches!(
        encode_webp(&rgba_small, &mut Vec::new(), 8, 8, 4, &cfg, &mut enc_tracker),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
}

#[test]
fn test_webp_pipeline_and_tiffcp_differential() {
    let reg = CodecRegistry::new();
    reg.register_codec(Box::new(WebpCodec::new()));

    let w = 16_u32;
    let h = 12_u32;
    let rgba = make_rgb_pattern(w, h, 4);

    // Rust TiffPipeline write + read roundtrip (lossless exact RGBA).
    let mut mem_buf = Vec::new();
    {
        let io = Box::new(MemoryIo::from_vec(Vec::new(), "webp_mem"));
        let mut pipe = TiffPipeline::create_with_registry(io, "wl", reg.clone()).unwrap();
        pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w]))
            .unwrap();
        pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h]))
            .unwrap();
        pipe.set_field(
            tiff_core::tags::TIFFTAG_BITSPERSAMPLE,
            TagValue::Short(vec![8]),
        )
        .unwrap();
        pipe.set_field(
            tiff_core::tags::TIFFTAG_SAMPLESPERPIXEL,
            TagValue::Short(vec![4]),
        )
        .unwrap();
        pipe.set_field(
            TIFFTAG_EXTRASAMPLES,
            TagValue::Short(vec![EXTRASAMPLE_UNASSALPHA]),
        )
        .unwrap();
        pipe.set_field(
            tiff_core::tags::TIFFTAG_PHOTOMETRIC,
            TagValue::Short(vec![PHOTOMETRIC_RGB]),
        )
        .unwrap();
        pipe.set_field(
            tiff_core::tags::TIFFTAG_PLANARCONFIG,
            TagValue::Short(vec![PLANARCONFIG_CONTIG]),
        )
        .unwrap();
        pipe.set_field(
            tiff_core::tags::TIFFTAG_COMPRESSION,
            TagValue::Short(vec![COMPRESSION_WEBP]),
        )
        .unwrap();
        pipe.set_field(tiff_core::tags::TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![h]))
            .unwrap();
        pipe.set_field(TIFFTAG_WEBP_LOSSLESS, TagValue::SLong(vec![1]))
            .unwrap();
        pipe.set_field(TIFFTAG_WEBP_LEVEL, TagValue::SLong(vec![90]))
            .unwrap();
        pipe.write_encoded_strip(0, &rgba).unwrap();
        pipe.write_directory().unwrap();
        pipe.flush().unwrap();
        let mut doc = pipe.into_document().unwrap();
        let sz = doc.io_size().unwrap() as usize;
        mem_buf.resize(sz, 0);
        doc.read_raw_at(0, &mut mem_buf).unwrap();
    }

    {
        let io = Box::new(MemoryIo::from_vec(mem_buf.clone(), "webp_mem_r"));
        let mut pipe = TiffPipeline::open_with_options(
            io,
            "r",
            OpenOptions::default(),
            std::sync::Arc::new(tiff_io::stream::NoopDiagnosticHandler),
            reg.clone(),
        )
        .unwrap();
        let mut got = vec![0_u8; rgba.len()];
        assert_eq!(pipe.read_encoded_strip(0, &mut got).unwrap(), rgba.len());
        assert_eq!(got, rgba);
    }

    // Differential check against system `/usr/bin/tiffcp -c webp:p100`.
    if !Path::new("/usr/bin/tiffcp").exists() {
        return;
    }
    let tmp = TempDirGuard::new("diff");
    let rust_tif = tmp.path("rust_webp.tif");
    let c_none_tif = tmp.path("c_from_rust.tif");
    let c_webp_tif = tmp.path("c_webp.tif");
    fs::write(&rust_tif, &mem_buf).unwrap();

    let st = Command::new("/usr/bin/tiffcp")
        .args(["-c", "none", rust_tif.to_str().unwrap(), c_none_tif.to_str().unwrap()])
        .status()
        .unwrap();
    assert!(st.success());

    let st2 = Command::new("/usr/bin/tiffcp")
        .args(["-c", "webp:p100", c_none_tif.to_str().unwrap(), c_webp_tif.to_str().unwrap()])
        .status()
        .unwrap();
    assert!(st2.success());

    // Read C-encoded lossless WebP back via Rust TiffPipeline.
    let fio = Box::new(FileIo::open_str(&c_webp_tif, "r").unwrap());
    let mut pipe = TiffPipeline::open_with_options(
        fio,
        "r",
        OpenOptions::default(),
        std::sync::Arc::new(tiff_io::stream::NoopDiagnosticHandler),
        reg,
    )
    .unwrap();
    let mut c_decoded = vec![0_u8; rgba.len()];
    assert_eq!(
        pipe.read_encoded_strip(0, &mut c_decoded).unwrap(),
        rgba.len()
    );
    assert_eq!(c_decoded, rgba);
}
