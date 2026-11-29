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

use tiff_core::tags::{COMPRESSION_JBIG, FILLORDER_MSB2LSB, PHOTOMETRIC_MINISWHITE, PLANARCONFIG_CONTIG};
use tiff_io::codec_hooks::CodecFieldVal;

use super::*;

fn make_bilevel_chunk(w: u32, h: u32, fill_order: u16, planar: u16) -> ChunkInfo {
    let row_bytes = u64::from(w.div_ceil(8));
    ChunkInfo {
        width: w,
        rows: h,
        row_bytes,
        expected_decoded_bytes: (row_bytes as usize) * (h as usize),
        bits_per_sample: 1,
        samples_per_pixel: 1,
        planar_config: planar,
        photometric: PHOTOMETRIC_MINISWHITE,
        fill_order,
        ..Default::default()
    }
}

fn make_bilevel_dir(w: u32, h: u32, fill_order: u16, planar: u16) -> CodecDirSnapshot {
    CodecDirSnapshot {
        compression: COMPRESSION_JBIG,
        width: w,
        length: h,
        bits_per_sample: 1,
        samples_per_pixel: 1,
        planar_config: planar,
        photometric: PHOTOMETRIC_MINISWHITE,
        fill_order,
        rows_per_strip: h,
        ..Default::default()
    }
}

#[test]
fn test_jbig_shared_metadata_and_config() {
    let cfg = JbigConfig::default().with_max_ratio(10).with_max_decoded_bytes(4096);
    assert_eq!(cfg.max_ratio, 10);
    assert_eq!(cfg.max_decoded_bytes, 4096);

    let mut codec = JbigCodec::with_config(cfg.clone());
    assert_eq!(codec.config(), &cfg);
    assert_eq!(codec.scheme(), COMPRESSION_JBIG);
    assert_eq!(codec.name(), "ISO JBIG");
    assert!(codec.codec_fields().is_empty());

    codec.set_max_ratio(77);
    assert_eq!(codec.config().max_ratio, 77);
    assert!(!codec
        .vset_field(12345, CodecFieldVal::I32(1))
        .unwrap());
    assert!(codec.vget_field(12345).is_none());
    codec.cleanup();

    let cloned = codec.clone_codec();
    assert_eq!(cloned.scheme(), COMPRESSION_JBIG);

    let default_codec = JbigCodec::default();
    assert_eq!(default_codec.config(), &JbigConfig::new());
}

#[cfg(not(feature = "jbig"))]
mod stub_tests {
    use tiff_core::error::TiffError;
    use tiff_io::codec_hooks::NoopCodecIoContext;

    use super::*;

    fn assert_unsupported<T: std::fmt::Debug>(res: TiffResult<T>) {
        match res {
            Err(TiffError::Unsupported(msg)) => {
                assert_eq!(msg, "ISO JBIG compression support is not configured");
            }
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    #[test]
    fn test_jbig_disabled_stub() {
        let mut codec = JbigCodec::new();
        assert!(!codec.can_encode());
        assert!(!codec.can_decode());
        assert!(!codec.handles_fill_order());

        let dir = make_bilevel_dir(16, 8, FILLORDER_MSB2LSB, PLANARCONFIG_CONTIG);
        let chunk = make_bilevel_chunk(16, 8, FILLORDER_MSB2LSB, PLANARCONFIG_CONTIG);
        let mut io = NoopCodecIoContext::new();
        let mut tracker = AllocTracker::default();
        let input = [0_u8; 16];
        let mut out_vec = Vec::new();
        let mut out_slice = [0_u8; 16];

        assert_unsupported(codec.setup_decode(&dir, &mut io));
        assert_unsupported(codec.setup_encode(&dir));
        let mut multistrip_dir = dir.clone();
        multistrip_dir.rows_per_strip = 4;
        assert_unsupported(codec.setup_encode(&multistrip_dir));
        let mut tiled_dir = dir.clone();
        tiled_dir.is_tiled = true;
        assert_unsupported(codec.setup_encode(&tiled_dir));
        assert_unsupported(codec.pre_decode(0, &dir));
        assert_unsupported(codec.pre_encode(0, &dir));
        assert_unsupported(codec.encode_chunk(&input, &mut out_vec, &chunk, &mut tracker));
        assert_unsupported(codec.decode_chunk(&input, &mut out_slice, &chunk, &mut tracker));
        assert_unsupported(encode_jbig(&input, &mut out_vec, &chunk, &mut tracker));
        assert_unsupported(decode_jbig(
            &input,
            &mut out_slice,
            &chunk,
            codec.config(),
            &mut tracker,
        ));
    }
}

#[cfg(feature = "jbig")]
mod native_tests {
    use std::ffi::c_void;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::ptr;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use tiff_core::alloc::OpenOptions;
    use tiff_core::error::TiffError;
    use tiff_core::swab::reverse_bits;
    use tiff_core::tags::{
        FILLORDER_LSB2MSB, PHOTOMETRIC_MINISBLACK, PLANARCONFIG_SEPARATE, TIFFTAG_BITSPERSAMPLE,
        TIFFTAG_COMPRESSION, TIFFTAG_FILLORDER, TIFFTAG_IMAGELENGTH, TIFFTAG_IMAGEWIDTH,
        TIFFTAG_PHOTOMETRIC, TIFFTAG_PLANARCONFIG, TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLESPERPIXEL,
    };
    use tiff_io::codec_hooks::NoopCodecIoContext;
    use tiff_io::stream::{FileIo, MemoryIo, NoopDiagnosticHandler};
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
                "libtiff_rs_jbig_{prefix}_{}_{}",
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

    fn make_bilevel_pattern(w: u32, h: u32) -> Vec<u8> {
        let row_bytes = (w as usize).div_ceil(8);
        let mut out = vec![0_u8; row_bytes * (h as usize)];
        for y in 0..h {
            for x in 0..w {
                let on = ((x * 7 + y * 13) % 5 < 2) || ((x ^ y) & 7 == 0);
                if on {
                    let byte_idx = (y as usize) * row_bytes + (x as usize) / 8;
                    out[byte_idx] |= 0x80 >> (x % 8);
                }
            }
        }
        out
    }

    fn tracker_with_limits(single: usize, cumulated: usize) -> AllocTracker {
        let opts = OpenOptions::new()
            .with_max_single_mem_alloc(single)
            .with_max_cumulated_mem_alloc(cumulated);
        AllocTracker::new(&opts)
    }

    #[test]
    fn test_jbig_roundtrips_fill_order_and_odd_widths() {
        let mut tracker = AllocTracker::default();
        let cfg = JbigConfig::new();

        for (w, h, planar) in [
            (1, 1, PLANARCONFIG_CONTIG),
            (7, 5, PLANARCONFIG_CONTIG),
            (9, 13, PLANARCONFIG_SEPARATE),
            (37, 29, PLANARCONFIG_CONTIG),
            (128, 64, PLANARCONFIG_CONTIG),
        ] {
            let pixels = make_bilevel_pattern(w, h);
            let chunk_msb = make_bilevel_chunk(w, h, FILLORDER_MSB2LSB, planar);
            let chunk_lsb = make_bilevel_chunk(w, h, FILLORDER_LSB2MSB, planar);

            let mut enc_msb = Vec::new();
            let mut enc_lsb = Vec::new();
            encode_jbig(&pixels, &mut enc_msb, &chunk_msb, &mut tracker).unwrap();
            encode_jbig(&pixels, &mut enc_lsb, &chunk_lsb, &mut tracker).unwrap();

            // `tif_jbig.c` parity: MSB2LSB is byte-wise bit-reversed BIE; LSB2MSB is un-reversed BIE.
            let mut rev_lsb = enc_lsb.clone();
            reverse_bits(&mut rev_lsb);
            assert_eq!(enc_msb, rev_lsb);

            let mut dec_msb = vec![0_u8; pixels.len()];
            let mut dec_lsb = vec![0_u8; pixels.len()];
            let after_enc = tracker.current_cumulated();
            assert_eq!(
                decode_jbig(&enc_msb, &mut dec_msb, &chunk_msb, &cfg, &mut tracker).unwrap(),
                pixels.len()
            );
            assert_eq!(
                decode_jbig(&enc_lsb, &mut dec_lsb, &chunk_lsb, &cfg, &mut tracker).unwrap(),
                pixels.len()
            );
            assert_eq!(tracker.current_cumulated(), after_enc);
            assert_eq!(dec_msb, pixels);
            assert_eq!(dec_lsb, pixels);
        }
    }

    #[test]
    fn test_jbig_codec_trait_hooks_and_validations() {
        let mut codec = JbigCodec::new();
        assert!(codec.can_encode());
        assert!(codec.can_decode());
        assert!(codec.handles_fill_order());

        let mut io = NoopCodecIoContext::new();
        let dir = make_bilevel_dir(16, 8, FILLORDER_MSB2LSB, PLANARCONFIG_CONTIG);
        codec.setup_decode(&dir, &mut io).unwrap();
        codec.setup_encode(&dir).unwrap();
        codec.pre_decode(0, &dir).unwrap();
        codec.pre_encode(0, &dir).unwrap();

        let mut bad_bps = dir.clone();
        bad_bps.bits_per_sample = 8;
        assert!(codec.setup_decode(&bad_bps, &mut io).is_err());

        let mut bad_spp = dir.clone();
        bad_spp.samples_per_pixel = 3;
        assert!(codec.setup_encode(&bad_spp).is_err());

        let mut bad_planar = dir.clone();
        bad_planar.planar_config = 9;
        assert!(codec.pre_decode(0, &bad_planar).is_err());

        let mut multistrip_dir = dir.clone();
        multistrip_dir.rows_per_strip = 4;
        let ms_err = codec.setup_encode(&multistrip_dir).unwrap_err().to_string();
        assert!(ms_err.contains("Multistrip images not supported"), "{ms_err}");

        let mut tiled_dir = dir.clone();
        tiled_dir.is_tiled = true;
        let tile_err = codec.setup_encode(&tiled_dir).unwrap_err().to_string();
        assert!(tile_err.contains("Tiles not supported in JBIG"), "{tile_err}");

        let chunk = make_bilevel_chunk(16, 8, FILLORDER_MSB2LSB, PLANARCONFIG_CONTIG);
        let pixels = make_bilevel_pattern(16, 8);
        let mut tracker = AllocTracker::default();
        let mut encoded = Vec::new();
        codec
            .encode_chunk(&pixels, &mut encoded, &chunk, &mut tracker)
            .unwrap();
        let mut decoded = vec![0_u8; pixels.len()];
        assert_eq!(
            codec
                .decode_chunk(&encoded, &mut decoded, &chunk, &mut tracker)
                .unwrap(),
            pixels.len()
        );
        assert_eq!(decoded, pixels);

        // Invalid chunk validations on both encode and decode paths.
        let mut bad_expected = chunk.clone();
        bad_expected.expected_decoded_bytes = 2;
        assert!(codec
            .decode_chunk(&encoded, &mut decoded, &bad_expected, &mut tracker)
            .is_err());

        let mut zero_width = chunk.clone();
        zero_width.width = 0;
        assert!(encode_jbig(&pixels, &mut Vec::new(), &zero_width, &mut tracker).is_err());
        assert!(decode_jbig(&encoded, &mut decoded, &zero_width, codec.config(), &mut tracker).is_err());

        let mut zero_rows = chunk.clone();
        zero_rows.rows = 0;
        assert!(encode_jbig(&pixels, &mut Vec::new(), &zero_rows, &mut tracker).is_err());
        assert!(decode_jbig(&encoded, &mut decoded, &zero_rows, codec.config(), &mut tracker).is_err());

        let mut bad_bps_c = chunk.clone();
        bad_bps_c.bits_per_sample = 8;
        assert!(encode_jbig(&pixels, &mut Vec::new(), &bad_bps_c, &mut tracker).is_err());
        assert!(decode_jbig(&encoded, &mut decoded, &bad_bps_c, codec.config(), &mut tracker).is_err());

        let mut bad_planar_c = chunk.clone();
        bad_planar_c.planar_config = 9;
        assert!(encode_jbig(&pixels, &mut Vec::new(), &bad_planar_c, &mut tracker).is_err());
        assert!(decode_jbig(&encoded, &mut decoded, &bad_planar_c, codec.config(), &mut tracker).is_err());

        let mut bad_fill = chunk.clone();
        bad_fill.fill_order = 9;
        assert!(encode_jbig(&pixels, &mut Vec::new(), &bad_fill, &mut tracker).is_err());

        let huge_chunk = ChunkInfo {
            width: u32::MAX,
            rows: u32::MAX,
            bits_per_sample: 1,
            samples_per_pixel: 1,
            planar_config: PLANARCONFIG_CONTIG,
            fill_order: FILLORDER_MSB2LSB,
            ..Default::default()
        };
        assert!(encode_jbig(&pixels, &mut Vec::new(), &huge_chunk, &mut tracker).is_err());

        assert!(encode_jbig(&pixels[..4], &mut Vec::new(), &chunk, &mut tracker).is_err());
        assert!(decode_jbig(
            &encoded,
            &mut decoded[..4],
            &chunk,
            codec.config(),
            &mut tracker
        )
        .is_err());
    }

    #[test]
    fn test_jbig_security_guards_bih_validation_and_corrupt_streams() {
        let mut tracker = AllocTracker::default();
        let w = 32_u32;
        let h = 32_u32;
        let pixels = make_bilevel_pattern(w, h);
        let chunk_lsb = make_bilevel_chunk(w, h, FILLORDER_LSB2MSB, PLANARCONFIG_CONTIG);
        let mut bie = Vec::new();
        encode_jbig(&pixels, &mut bie, &chunk_lsb, &mut tracker).unwrap();

        let mut out = vec![0_u8; pixels.len()];

        // CompressionBombGuard: max_ratio, max_decoded_bytes, AllocTracker::max_single, and min().
        let t_none = AllocTracker::default();
        assert_eq!(
            imp::effective_bomb_guard(&JbigConfig::new(), &t_none).max_decoded_bytes,
            0
        );
        let t100 = tracker_with_limits(100, 0);
        assert_eq!(
            imp::effective_bomb_guard(&JbigConfig::new(), &t100).max_decoded_bytes,
            100
        );
        assert_eq!(
            imp::effective_bomb_guard(&JbigConfig::new().with_max_decoded_bytes(64), &t100)
                .max_decoded_bytes,
            64
        );

        assert!(matches!(
            decode_jbig(
                &bie,
                &mut out,
                &chunk_lsb,
                &JbigConfig::new().with_max_ratio(1),
                &mut tracker
            ),
            Err(TiffError::CompressionBomb { .. })
        ));
        assert!(matches!(
            decode_jbig(
                &bie,
                &mut out,
                &chunk_lsb,
                &JbigConfig::new().with_max_decoded_bytes(32),
                &mut tracker
            ),
            Err(TiffError::CompressionBomb { .. })
        ));

        // Cumulated allocation limit checked before BIH decode, and single/input copy limit checked inside alloc_bytes(input.len()).
        let mut tiny_cum = tracker_with_limits(0, 16);
        assert!(matches!(
            decode_jbig(
                &bie,
                &mut out,
                &chunk_lsb,
                &JbigConfig::new(),
                &mut tiny_cum
            ),
            Err(TiffError::AllocationLimitExceeded { .. })
        ));

        let small_pixels = make_bilevel_pattern(8, 1);
        let small_chunk = make_bilevel_chunk(8, 1, FILLORDER_LSB2MSB, PLANARCONFIG_CONTIG);
        let mut small_bie = Vec::new();
        encode_jbig(&small_pixels, &mut small_bie, &small_chunk, &mut tracker).unwrap();
        assert!(small_bie.len() > 16);
        let mut small_input_limit = tracker_with_limits(16, 16);
        let mut small_out = [0_u8; 1];
        assert!(matches!(
            decode_jbig(
                &small_bie,
                &mut small_out,
                &small_chunk,
                &JbigConfig::new(),
                &mut small_input_limit
            ),
            Err(TiffError::AllocationLimitExceeded { .. })
        ));
        assert_eq!(small_input_limit.current_cumulated(), 0);

        // AllocTracker limit during encode: src_buf failure AND callback reserve failure.
        let mut encode_tiny = tracker_with_limits(16, 16);
        assert!(matches!(
            encode_jbig(&pixels, &mut Vec::new(), &chunk_lsb, &mut encode_tiny),
            Err(TiffError::AllocationLimitExceeded { .. })
        ));

        // Expected src_buf is 128 bytes; set cumulated cap to 136 so src_buf fits, callback reserve fails!
        let mut enc_cb_fail = tracker_with_limits(0, 136);
        let mut out_partial = Vec::new();
        assert!(matches!(
            encode_jbig(&pixels, &mut out_partial, &chunk_lsb, &mut enc_cb_fail),
            Err(TiffError::AllocationLimitExceeded { .. })
        ));
        assert!(out_partial.is_empty());
        assert_eq!(enc_cb_fail.current_cumulated(), 0);

        // Direct callback defensive edge checks (null pointers / zero length / prior error).
        let mut byte = 0_u8;
        let mut cb_vec = Vec::new();
        let mut cb_tracker = AllocTracker::default();
        let mut cb_ctx = imp::JbgEncOutCtx {
            out: &mut cb_vec,
            tracker: &mut cb_tracker,
            reserved_bytes: 0,
            err: Some(imp::jbig_err("prior")),
        };
        // SAFETY: Passing null/empty or initialized `cb_ctx` tests callback defensive guards.
        unsafe {
            imp::jbig_data_out_cb(ptr::null_mut(), 10, ptr::null_mut());
            imp::jbig_data_out_cb(&mut byte, 0, (&mut cb_ctx as *mut imp::JbgEncOutCtx<'_>).cast::<c_void>());
            imp::jbig_data_out_cb(&mut byte, 1, (&mut cb_ctx as *mut imp::JbgEncOutCtx<'_>).cast::<c_void>());
        }
        assert!(cb_vec.is_empty());

        // Truncated BIH (< 20 bytes).
        assert!(decode_jbig(
            &bie[..12],
            &mut out,
            &chunk_lsb,
            &JbigConfig::new(),
            &mut tracker
        )
        .is_err());

        // Malformed BIH fields: planes=2, dl>d, d>JBIG_MAX_LAYERS, l0=0, xd!=w, yd=0, yd>chunk.rows.
        for mutate in [
            (|b: &mut [u8]| b[2] = 2) as fn(&mut [u8]),
            |b| b[0] = b[1].wrapping_add(1),
            |b| b[1] = 21,
            |b| b[12..16].copy_from_slice(&0_u32.to_be_bytes()),
            |b| b[4..8].copy_from_slice(&64_u32.to_be_bytes()),
            |b| b[8..12].copy_from_slice(&0_u32.to_be_bytes()),
            |b| b[8..12].copy_from_slice(&33_u32.to_be_bytes()),
        ] {
            let mut bad = bie.clone();
            mutate(&mut bad);
            let before = tracker.current_cumulated();
            assert!(decode_jbig(
                &bad,
                &mut out,
                &chunk_lsb,
                &JbigConfig::new(),
                &mut tracker
            )
            .is_err());
            assert_eq!(tracker.current_cumulated(), before);
        }

        // Truncated PSCD stream (only 20-byte BIH -> JBG_EAGAIN).
        assert!(decode_jbig(
            &bie[..20],
            &mut out,
            &chunk_lsb,
            &JbigConfig::new(),
            &mut tracker
        )
        .is_err());

        // Decoded stream whose actual height (16) is smaller than expected chunk.rows (32)
        // succeeds with `JBG_EOK` and zero-fills the remainder (`tif_jbig.c` short-image parity).
        let half_pixels = make_bilevel_pattern(w, 16);
        let half_chunk = make_bilevel_chunk(w, 16, FILLORDER_LSB2MSB, PLANARCONFIG_CONTIG);
        let mut half_bie = Vec::new();
        encode_jbig(&half_pixels, &mut half_bie, &half_chunk, &mut tracker).unwrap();
        out.fill(0xAA);
        assert_eq!(
            decode_jbig(
                &half_bie,
                &mut out,
                &chunk_lsb,
                &JbigConfig::new(),
                &mut tracker
            )
            .unwrap(),
            pixels.len()
        );
        assert_eq!(&out[..half_pixels.len()], half_pixels.as_slice());
        assert!(out[half_pixels.len()..].iter().all(|&b| b == 0));

        // T.85 VLENGTH + NEWLEN stream: BIH announces yd1=64 (> chunk.rows=16), and `jbg_newlen`
        // updates BIH height in-place to 16 before validation and decoding (for both fill orders).
        extern "C" {
            fn jbg_enc_options(
                s: *mut imp::JbgEncState,
                order: std::ffi::c_int,
                options: std::ffi::c_int,
                l0: std::ffi::c_ulong,
                mx: std::ffi::c_int,
                my: std::ffi::c_int,
            );
        }
        let mut vlen_bie = Vec::new();
        let mut src_plane = half_pixels.clone();
        let mut plane_ptr = src_plane.as_mut_ptr();
        let mut vlen_ctx = imp::JbgEncOutCtx {
            out: &mut vlen_bie,
            tracker: &mut tracker,
            reserved_bytes: 0,
            err: None,
        };
        let mut enc = imp::JbgEncGuard::new_uninit();
        // SAFETY: Valid `JbgEncState`, 32x16 plane, `JBG_VLENGTH=0x20`, and pinned output context.
        unsafe {
            imp::jbg_enc_init(
                &mut *enc.state,
                32,
                16,
                1,
                &mut plane_ptr,
                imp::jbig_data_out_cb,
                (&mut vlen_ctx as *mut imp::JbgEncOutCtx<'_>).cast::<c_void>(),
            );
            enc.initialized = true;
            enc.state.yd1 = 64;
            jbg_enc_options(&mut *enc.state, 0x03, 0x160, 8, 16, 0);
            imp::jbg_enc_out(&mut *enc.state);
        }
        drop(enc);
        let vlen_reserved = vlen_ctx.reserved_bytes;
        tracker.record_free(vlen_reserved);
        assert_eq!(u32::from_be_bytes(vlen_bie[8..12].try_into().unwrap()), 64);

        let mut vlen_out = vec![0_u8; half_pixels.len()];
        assert_eq!(
            decode_jbig(
                &vlen_bie,
                &mut vlen_out,
                &half_chunk,
                &JbigConfig::new(),
                &mut tracker
            )
            .unwrap(),
            half_pixels.len()
        );
        assert_eq!(vlen_out, half_pixels);

        let mut vlen_msb = vlen_bie.clone();
        reverse_bits(&mut vlen_msb);
        let half_chunk_msb = make_bilevel_chunk(w, 16, FILLORDER_MSB2LSB, PLANARCONFIG_CONTIG);
        let mut vlen_msb_out = vec![0_u8; half_pixels.len()];
        assert_eq!(
            decode_jbig(
                &vlen_msb,
                &mut vlen_msb_out,
                &half_chunk_msb,
                &JbigConfig::new(),
                &mut tracker
            )
            .unwrap(),
            half_pixels.len()
        );
        assert_eq!(vlen_msb_out, half_pixels);
    }

    #[test]
    fn test_jbig_pipeline_and_tiffcp_differential() {
        let reg = CodecRegistry::new();
        reg.register_codec(Box::new(JbigCodec::new()));

        let w = 45_u32;
        let h = 24_u32;
        let pixels = make_bilevel_pattern(w, h);

        for fill_order in [FILLORDER_MSB2LSB, FILLORDER_LSB2MSB] {
            let mut mem_buf = Vec::new();
            {
                let io = Box::new(MemoryIo::from_vec(Vec::new(), "jbig_mem"));
                let mut pipe = TiffPipeline::create_with_registry(io, "wl", reg.clone()).unwrap();
                pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w]))
                    .unwrap();
                pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h]))
                    .unwrap();
                pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![1]))
                    .unwrap();
                pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]))
                    .unwrap();
                pipe.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_MINISBLACK]))
                    .unwrap();
                pipe.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_CONTIG]))
                    .unwrap();
                pipe.set_field(TIFFTAG_FILLORDER, TagValue::Short(vec![fill_order]))
                    .unwrap();
                pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_JBIG]))
                    .unwrap();
                // LibTIFF `tif_jbig.c` supports single-strip images (`RowsPerStrip >= ImageLength`).
                pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![h]))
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
                Box::new(MemoryIo::from_vec(mem_buf.clone(), "jbig_mem_r")),
                "r",
                OpenOptions::default(),
                Arc::new(NoopDiagnosticHandler),
                reg.clone(),
            )
            .unwrap();
            let mut got = vec![0_u8; pixels.len()];
            assert_eq!(
                rd.read_encoded_strip(0, &mut got).unwrap(),
                pixels.len()
            );
            assert_eq!(got, pixels);

            // Bidirectional differential test vs system `/usr/bin/tiffcp -c jbig`.
            let tiffcp = Path::new("/usr/bin/tiffcp");
            if !tiffcp.exists() {
                continue;
            }
            let tmp = TempDirGuard::new("diff");
            let rs_tif = tmp.path("rs_jbig.tif");
            let sys_none = tmp.path("sys_none.tif");
            let sys_jbig = tmp.path("sys_jbig.tif");
            let sys_jbig_lsb = tmp.path("sys_jbig_lsb.tif");
            fs::write(&rs_tif, &mem_buf).unwrap();

            let dec_out = Command::new(tiffcp)
                .args(["-c", "none", rs_tif.to_str().unwrap(), sys_none.to_str().unwrap()])
                .output()
                .expect("run tiffcp -c none");
            assert!(
                dec_out.status.success(),
                "tiffcp failed to decode Rust JBIG: {}",
                String::from_utf8_lossy(&dec_out.stderr)
            );

            // Re-encode uncompressed TIFF using `tiffcp -c jbig` (MSB2LSB) and `-f lsb2msb`,
            // then verify Rust reads both identically to `pixels`.
            for (extra_args, out_path) in [
                (&["-c", "jbig"][..], &sys_jbig),
                (&["-c", "jbig", "-f", "lsb2msb"][..], &sys_jbig_lsb),
            ] {
                let enc_out = Command::new(tiffcp)
                    .args(extra_args)
                    .args([sys_none.to_str().unwrap(), out_path.to_str().unwrap()])
                    .output()
                    .expect("run tiffcp -c jbig");
                assert!(
                    enc_out.status.success(),
                    "tiffcp -c jbig failed: {}",
                    String::from_utf8_lossy(&enc_out.stderr)
                );

                let mut rd_sys = TiffPipeline::open_with_options(
                    Box::new(FileIo::open_str(out_path, "r").unwrap()),
                    "r",
                    OpenOptions::default(),
                    Arc::new(NoopDiagnosticHandler),
                    reg.clone(),
                )
                .unwrap();
                let mut sys_got = vec![0_u8; pixels.len()];
                assert_eq!(
                    rd_sys.read_encoded_strip(0, &mut sys_got).unwrap(),
                    pixels.len()
                );
                assert_eq!(sys_got, pixels);
            }
        }
    }
}
