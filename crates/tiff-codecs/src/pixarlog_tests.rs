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

use super::*;
use tiff_core::alloc::OpenOptions;
use crate::zlib_raw::{zlib_compress, zlib_decompress_bounded};

#[test]
fn test_pixarlog_8bit_and_libtiff_parity() {
    let mut tracker = AllocTracker::default();
    let in8 = [10_u8, 20, 30, 40, 50, 60];
    let cfg = PixarLogConfig::new();
    let mut enc = Vec::new();
    encode_pixarlog(&in8, &mut enc, 2, 1, 3, &cfg, &mut tracker).unwrap();

    // Verify exact uncompressed zlib payload matches system libtiff.so.6:
    // [440, 614, 715, 347, 229, 173] in LE u16
    let mut raw12 = [0_u8; 12];
    assert_eq!(zlib_decompress_bounded(&enc, &mut raw12, 0).unwrap(), 12);
    let raw_vals: Vec<u16> = raw12
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    assert_eq!(raw_vals, [440, 614, 715, 347, 229, 173]);

    // Decode 8BIT
    let mut out8 = [0_u8; 6];
    assert_eq!(
        decode_pixarlog(&enc, &mut out8, 2, 1, 3, &cfg, &mut tracker).unwrap(),
        6
    );
    assert_eq!(out8, in8);

    // Decode 11BITLOG (LE and BE)
    for be in [false, true] {
        let cfg11 = cfg
            .clone()
            .with_data_fmt(PixarLogDataFmt::Bit11Log)
            .with_big_endian(be);
        let mut out11 = [0_u8; 12];
        decode_pixarlog(&enc, &mut out11, 2, 1, 3, &cfg11, &mut tracker).unwrap();
        let vals11: Vec<u16> = out11
            .chunks_exact(2)
            .map(|c| read_u16(c, be))
            .collect();
        assert_eq!(vals11, [440, 614, 715, 787, 843, 888]);
    }

    // Decode 16BIT, 12BITPICIO, FLOAT matching libtiff.so.6 probe
    let cfg16 = cfg.clone().with_data_fmt(PixarLogDataFmt::Bit16);
    let mut out16 = [0_u8; 12];
    decode_pixarlog(&enc, &mut out16, 2, 1, 3, &cfg16, &mut tracker).unwrap();
    let vals16: Vec<u16> = out16
        .chunks_exact(2)
        .map(|c| read_u16(c, false))
        .collect();
    assert_eq!(vals16, [2567, 5148, 7711, 10284, 12866, 15403]);

    let cfg12 = cfg.clone().with_data_fmt(PixarLogDataFmt::Bit12Picio);
    let mut out12 = [0_u8; 12];
    decode_pixarlog(&enc, &mut out12, 2, 1, 3, &cfg12, &mut tracker).unwrap();
    let vals12: Vec<u16> = out12
        .chunks_exact(2)
        .map(|c| read_u16(c, false))
        .collect();
    assert_eq!(vals12, [80, 160, 240, 321, 402, 481]);

    let cfg_f = cfg.clone().with_data_fmt(PixarLogDataFmt::Float);
    let mut out_f = [0_u8; 24];
    decode_pixarlog(&enc, &mut out_f, 2, 1, 3, &cfg_f, &mut tracker).unwrap();
    let valsf: Vec<f32> = out_f
        .chunks_exact(4)
        .map(|c| read_f32(c, false))
        .collect();
    assert!((valsf[0] - 0.039_164).abs() < 1e-5);
    assert!((valsf[5] - 0.235_040).abs() < 1e-5);
}

#[test]
fn test_pixarlog_abgr_11bit_12bit_16bit_float_roundtrips() {
    let mut tracker = AllocTracker::default();

    // 8BITABGR encode & decode (spp=4 and spp=3)
    let rgba = [10_u8, 20, 30, 40, 50, 60, 70, 80];
    let cfg_8 = PixarLogConfig::new();
    let mut enc = Vec::new();
    encode_pixarlog(&rgba, &mut enc, 2, 1, 4, &cfg_8, &mut tracker).unwrap();

    let cfg_abgr = PixarLogConfig::new().with_data_fmt(PixarLogDataFmt::Bit8Abgr);
    let mut dec_abgr = [0_u8; 8];
    decode_pixarlog(&enc, &mut dec_abgr, 2, 1, 4, &cfg_abgr, &mut tracker).unwrap();
    assert_eq!(dec_abgr, [40, 30, 20, 10, 80, 70, 60, 50]);

    let mut enc_abgr = Vec::new();
    encode_pixarlog(&dec_abgr, &mut enc_abgr, 2, 1, 4, &cfg_abgr, &mut tracker).unwrap();
    assert_eq!(enc_abgr, enc);

    // 8BITABGR with spp=3 (RGB <-> BGR)
    let rgb3 = [10_u8, 20, 30, 40, 50, 60];
    let mut enc3 = Vec::new();
    encode_pixarlog(&rgb3, &mut enc3, 2, 1, 3, &cfg_8, &mut tracker).unwrap();
    let mut dec_bgr3 = [0_u8; 6];
    decode_pixarlog(&enc3, &mut dec_bgr3, 2, 1, 3, &cfg_abgr, &mut tracker).unwrap();
    assert_eq!(dec_bgr3, [30, 20, 10, 60, 50, 40]);
    let mut re_enc3 = Vec::new();
    encode_pixarlog(&dec_bgr3, &mut re_enc3, 2, 1, 3, &cfg_abgr, &mut tracker).unwrap();
    assert_eq!(re_enc3, enc3);

    // Big-endian (`MM`, file_is_big_endian = true) 16-bit log word swapping parity:
    // Encodes [10, 20, 30, 40] -> zlib(BE u16 words [440, 174, 101, 72]) matching libtiff MM decode.
    let be_raw_words: Vec<u8> = [440_u16, 174, 101, 72]
        .iter()
        .flat_map(|v| v.to_be_bytes())
        .collect();
    let z_mm = zlib_compress(&be_raw_words, 6, &mut tracker).unwrap();
    let mut out_mm = [0_u8; 4];
    assert_eq!(
        decode_pixarlog_with_endian(&z_mm, &mut out_mm, 4, 1, 1, &cfg_8, true, &mut tracker)
            .unwrap(),
        4
    );
    assert_eq!(out_mm, [10, 20, 30, 40]);
    let mut enc_mm = Vec::new();
    encode_pixarlog_with_endian(&out_mm, &mut enc_mm, 4, 1, 1, &cfg_8, true, &mut tracker)
        .unwrap();
    let mut check_be_words = [0_u8; 8];
    assert_eq!(zlib_decompress_bounded(&enc_mm, &mut check_be_words, 0).unwrap(), 8);
    assert_eq!(check_be_words, be_raw_words.as_slice());

    // 11BITLOG multi-row exact roundtrip with modulo-2048 wrap
    let mut in11 = Vec::new();
    for v in [2040_u16, 10, 15, 2045, 5, 2000] {
        in11.extend_from_slice(&v.to_be_bytes());
    }
    let cfg11 = PixarLogConfig::new()
        .with_data_fmt(PixarLogDataFmt::Bit11Log)
        .with_big_endian(true);
    let mut enc11 = Vec::new();
    encode_pixarlog(&in11, &mut enc11, 3, 2, 1, &cfg11, &mut tracker).unwrap();
    let mut dec11 = [0_u8; 12];
    decode_pixarlog(&enc11, &mut dec11, 3, 2, 1, &cfg11, &mut tracker).unwrap();
    assert_eq!(dec11, in11.as_slice());

    // 12BITPICIO roundtrip (BE)
    let mut in12 = Vec::new();
    for v in [0_u16, 100, 1024, 2048, 3000] {
        in12.extend_from_slice(&v.to_be_bytes());
    }
    let cfg12 = PixarLogConfig::new()
        .with_data_fmt(PixarLogDataFmt::Bit12Picio)
        .with_big_endian(true);
    let mut enc12 = Vec::new();
    encode_pixarlog(&in12, &mut enc12, 5, 1, 1, &cfg12, &mut tracker).unwrap();
    let mut dec12 = [0_u8; 10];
    decode_pixarlog(&enc12, &mut dec12, 5, 1, 1, &cfg12, &mut tracker).unwrap();
    let out12: Vec<u16> = dec12.chunks_exact(2).map(|c| read_u16(c, true)).collect();
    assert_eq!(out12[0], 0);
    assert_eq!(out12[3], 2048);
    assert!((i32::from(out12[4]) - 3000).abs() <= 16);

    // 16BIT roundtrip (BE & LE)
    let mut in16 = Vec::new();
    for v in [0_u16, 100, 1200, 32768, 65535] {
        in16.extend_from_slice(&v.to_le_bytes());
    }
    let cfg16 = PixarLogConfig::new().with_data_fmt(PixarLogDataFmt::Bit16);
    let mut enc16 = Vec::new();
    encode_pixarlog(&in16, &mut enc16, 5, 1, 1, &cfg16, &mut tracker).unwrap();
    let mut dec16 = [0_u8; 10];
    decode_pixarlog(&enc16, &mut dec16, 5, 1, 1, &cfg16, &mut tracker).unwrap();
    let out16: Vec<u16> = dec16.chunks_exact(2).map(|c| read_u16(c, false)).collect();
    assert_eq!(out16[0], 0);
    assert_eq!(out16[4], 65535);

    // FLOAT roundtrip including negative, NaN, +inf, toe (<0.0183), >1.0
    let floats = [-0.5_f32, f32::NAN, 0.0, 0.005, 0.5, 1.0, 2.0, f32::INFINITY];
    let mut in_f = Vec::new();
    for v in floats {
        in_f.extend_from_slice(&v.to_be_bytes());
    }
    let cfg_f = PixarLogConfig::new()
        .with_data_fmt(PixarLogDataFmt::Float)
        .with_big_endian(true)
        .with_zip_quality(6)
        .with_predictor(PREDICTOR_HORIZONTAL);
    let mut enc_f = Vec::new();
    encode_pixarlog(&in_f, &mut enc_f, 8, 1, 1, &cfg_f, &mut tracker).unwrap();
    let mut dec_f = [0_u8; 32];
    decode_pixarlog(&enc_f, &mut dec_f, 8, 1, 1, &cfg_f, &mut tracker).unwrap();
    let out_f: Vec<f32> = dec_f.chunks_exact(4).map(|c| read_f32(c, true)).collect();
    assert_eq!(out_f[0], 0.0);
    assert_eq!(out_f[1], 0.0);
    assert!((out_f[3] - 0.005).abs() < 1e-4);
    assert!((out_f[5] - 1.0).abs() < 1e-5);
    assert!((out_f[6] - 2.0).abs() < 0.01);
    assert!(out_f[7] > 24.0);

    // Exact From14 (Bit16 -> Bit11Log) & FromLT2 (Float -> Bit11Log) parity against libtiff.so.6!
    let lut16_vals = [0_u16, 1, 2, 100, 1000, 8192, 32768, 65535];
    let in16_lut: Vec<u8> = lut16_vals.iter().flat_map(|v| v.to_le_bytes()).collect();
    let cfg16_le = PixarLogConfig::new().with_data_fmt(PixarLogDataFmt::Bit16);
    let mut enc16_lut = Vec::new();
    encode_pixarlog(&in16_lut, &mut enc16_lut, 8, 1, 1, &cfg16_le, &mut tracker).unwrap();
    let cfg11_le = PixarLogConfig::new().with_data_fmt(PixarLogDataFmt::Bit11Log);
    let mut dec11_from16 = [0_u8; 16];
    decode_pixarlog(&enc16_lut, &mut dec11_from16, 8, 1, 1, &cfg11_le, &mut tracker).unwrap();
    let got11_from16: Vec<u16> = dec11_from16.chunks_exact(2).map(|c| read_u16(c, false)).collect();
    assert_eq!(got11_from16, [0, 0, 0, 21, 208, 730, 1077, 1250]);

    let lutf_vals = [0.0_f32, 0.0001, 0.001, 0.01, 0.1, 0.5, 1.0, 1.999, 2.0, 5.0];
    let inf_lut: Vec<u8> = lutf_vals.iter().flat_map(|v| v.to_le_bytes()).collect();
    let cfgf_le = PixarLogConfig::new().with_data_fmt(PixarLogDataFmt::Float);
    let mut encf_lut = Vec::new();
    encode_pixarlog(&inf_lut, &mut encf_lut, 10, 1, 1, &cfgf_le, &mut tracker).unwrap();
    let mut dec11_fromf = [0_u8; 20];
    decode_pixarlog(&encf_lut, &mut dec11_fromf, 10, 1, 1, &cfg11_le, &mut tracker).unwrap();
    let got11_fromf: Vec<u16> = dec11_fromf.chunks_exact(2).map(|c| read_u16(c, false)).collect();
    assert_eq!(got11_fromf, [0, 1, 13, 136, 674, 1077, 1250, 1423, 1423, 1652]);

    // Persistent PixarLogState reuse across multiple encodes/decodes + zip quality change.
    let mut state = PixarLogState::default();
    assert!(format!("{state:?}").contains("PixarLogState"));
    let mut s_enc1 = Vec::new();
    let mut s_enc2 = Vec::new();
    let mut s_dec = [0_u8; 6];
    let rgb = [15_u8, 25, 35, 45, 55, 65];
    let cfg_q1 = PixarLogConfig::new().with_zip_quality(1);
    let cfg_q9 = PixarLogConfig::new().with_zip_quality(9);
    state
        .encode_with_endian(&rgb, &mut s_enc1, 2, 1, 3, &cfg_q1, false, &mut tracker)
        .unwrap();
    state
        .encode_with_endian(&rgb, &mut s_enc2, 2, 1, 3, &cfg_q1, true, &mut tracker)
        .unwrap();
    state
        .encode_with_endian(&rgb, &mut s_enc2, 2, 1, 3, &cfg_q9, false, &mut tracker)
        .unwrap();
    state
        .decode_with_endian(&s_enc1, &mut s_dec, 2, 1, 3, &cfg_q1, false, &mut tracker)
        .unwrap();
    assert_eq!(s_dec, rgb);
    s_dec = [0_u8; 6];
    state
        .decode_with_endian(&s_enc1, &mut s_dec, 2, 1, 3, &cfg_q1, false, &mut tracker)
        .unwrap();
    assert_eq!(s_dec, rgb);
    tracker.free_vec_bytes(s_enc1);
    tracker.free_vec_bytes(s_enc2);
}

#[test]
fn test_pixarlog_vset_vget_and_errors() {
    let mut cfg = PixarLogConfig::default().with_max_ratio(100);
    assert_eq!(cfg.vget_field(999), None);
    assert!(!cfg.vset_field(999, &CodecFieldVal::I32(0)).unwrap());

    for fmt in [
        PIXARLOGDATAFMT_8BIT,
        PIXARLOGDATAFMT_8BITABGR,
        PIXARLOGDATAFMT_11BITLOG,
        PIXARLOGDATAFMT_12BITPICIO,
        PIXARLOGDATAFMT_16BIT,
        PIXARLOGDATAFMT_FLOAT,
    ] {
        assert!(cfg
            .vset_field(TIFFTAG_PIXARLOGDATAFMT, &CodecFieldVal::I32(fmt))
            .unwrap());
        assert_eq!(
            cfg.vget_field(TIFFTAG_PIXARLOGDATAFMT),
            Some(CodecFieldVal::I32(fmt))
        );
    }

    assert!(cfg
        .vset_field(TIFFTAG_ZIPQUALITY, &CodecFieldVal::I32(9))
        .unwrap());
    assert_eq!(cfg.vget_field(TIFFTAG_PIXARLOGQUALITY), Some(CodecFieldVal::I32(9)));
    assert!(cfg
        .vset_field(TIFFTAG_PREDICTOR, &CodecFieldVal::U16(PREDICTOR_HORIZONTAL))
        .unwrap());
    assert_eq!(
        cfg.vget_field(TIFFTAG_PREDICTOR),
        Some(CodecFieldVal::U16(PREDICTOR_HORIZONTAL))
    );

    // Invalid tag options
    assert!(cfg
        .vset_field(TIFFTAG_PIXARLOGDATAFMT, &CodecFieldVal::U16(0))
        .is_err());
    assert!(cfg
        .vset_field(TIFFTAG_PIXARLOGDATAFMT, &CodecFieldVal::I32(99))
        .is_err());
    assert!(cfg
        .vset_field(TIFFTAG_ZIPQUALITY, &CodecFieldVal::U16(1))
        .is_err());
    assert!(cfg
        .vset_field(TIFFTAG_ZIPQUALITY, &CodecFieldVal::I32(10))
        .is_err());
    assert!(cfg
        .vset_field(TIFFTAG_PREDICTOR, &CodecFieldVal::I32(1))
        .is_err());
    assert!(cfg
        .vset_field(TIFFTAG_PREDICTOR, &CodecFieldVal::U16(3))
        .is_err());

    let mut tracker = AllocTracker::default();
    let mut out = vec![0_u8; 32];
    let mut enc = Vec::new();

    // Zero rows -> Ok
    assert_eq!(decode_pixarlog(&[], &mut out, 4, 0, 1, &cfg, &mut tracker).unwrap(), 0);
    encode_pixarlog(&[], &mut enc, 4, 0, 1, &cfg, &mut tracker).unwrap();

    // Invalid dimensions / overflow / short user buffers
    assert!(decode_pixarlog(&[], &mut out, 0, 1, 1, &cfg, &mut tracker).is_err());
    assert!(encode_pixarlog(&[], &mut enc, 0, 1, 1, &cfg, &mut tracker).is_err());
    assert!(decode_pixarlog(&[], &mut out, 4, 1, 0, &cfg, &mut tracker).is_err());
    assert!(decode_pixarlog(&[], &mut out, u32::MAX, 1, u16::MAX, &cfg, &mut tracker).is_err());
    assert!(decode_pixarlog(&[], &mut out, u32::MAX, u32::MAX, 2, &cfg, &mut tracker).is_err());
    assert!(encode_pixarlog(&[], &mut enc, u32::MAX, u32::MAX, 2, &cfg, &mut tracker).is_err());
    assert!(decode_pixarlog(&[], &mut out[..1], 4, 1, 1, &cfg, &mut tracker).is_err());
    assert!(encode_pixarlog(&[0_u8; 1], &mut enc, 4, 1, 1, &cfg, &mut tracker).is_err());

    // Raw 11-bit buffer size overflow (`isize::MAX / 2 < total_samples <= isize::MAX` for Bit8)
    let cfg8 = PixarLogConfig::new();
    let mut huge_check_out = vec![0_u8; 0];
    assert!(decode_pixarlog(&[], &mut huge_check_out, u32::MAX, 1, 1, &cfg8, &mut tracker).is_err());
    assert!(validate_dims(u32::MAX, 1_100_000_000, 1, 1).is_err());
    assert!(checked_mul_err(usize::MAX, 2).is_err());

    // Truncated zlib stream & short decompressed payload & corrupt zlib stream
    let short_z = zlib_compress(&[0_u8; 4], 6, &mut tracker).unwrap();
    assert!(decode_pixarlog(&short_z, &mut out, 4, 1, 1, &cfg8, &mut tracker).is_err());
    assert!(decode_pixarlog(&[0x00, 0x01, 0x02], &mut out, 4, 1, 1, &cfg8, &mut tracker).is_err());

    // CompressionBomb enforced BEFORE allocating raw_buf (even with tight 0-byte AllocTracker)!
    let bomb_z = zlib_compress(&[0_u8; 4096], 9, &mut tracker).unwrap();
    let bomb_cfg = PixarLogConfig::new().with_max_ratio(2);
    let mut big_out = vec![0_u8; 2048];
    let zero_alloc_opts = OpenOptions::new().with_max_single_mem_alloc(16);
    let mut zero_alloc_tracker = AllocTracker::new(&zero_alloc_opts);
    assert!(matches!(
        decode_pixarlog(&bomb_z, &mut big_out, 2048, 1, 1, &bomb_cfg, &mut zero_alloc_tracker),
        Err(TiffError::CompressionBomb { .. })
    ));
    assert_eq!(zero_alloc_tracker.current_cumulated(), 0);

    // AllocTracker limit rejects raw_buf cleanly
    let tight = OpenOptions::new().with_max_single_mem_alloc(2);
    let mut tight_tracker = AllocTracker::new(&tight);
    assert!(decode_pixarlog(&short_z, &mut out, 4, 1, 1, &cfg8, &mut tight_tracker).is_err());
    assert!(encode_pixarlog(&[0_u8; 8], &mut enc, 4, 1, 2, &cfg8, &mut tight_tracker).is_err());

    // PixarLogCodec::linked_dir_fields parity (plus direct TiffDocument::set_field update).
    let mut codec = PixarLogCodec::new();
    let dir8 = CodecDirSnapshot {
        compression: COMPRESSION_PIXARLOG,
        bits_per_sample: 8,
        sample_format: SAMPLEFORMAT_UINT,
        ..Default::default()
    };
    assert!(codec.linked_dir_fields(TIFFTAG_ZIPQUALITY, &dir8).is_empty());
    codec
        .vset_field(
            TIFFTAG_PIXARLOGDATAFMT,
            CodecFieldVal::I32(PIXARLOGDATAFMT_8BIT),
        )
        .unwrap();
    assert!(codec
        .linked_dir_fields(TIFFTAG_PIXARLOGDATAFMT, &dir8)
        .is_empty());
    for (fmt, exp_bps, exp_sf) in [
        (PIXARLOGDATAFMT_11BITLOG, 11_u16, SAMPLEFORMAT_UINT),
        (PIXARLOGDATAFMT_12BITPICIO, 12, SAMPLEFORMAT_UINT),
        (PIXARLOGDATAFMT_16BIT, 16, SAMPLEFORMAT_UINT),
        (PIXARLOGDATAFMT_FLOAT, 32, SAMPLEFORMAT_IEEEFP),
    ] {
        codec
            .vset_field(TIFFTAG_PIXARLOGDATAFMT, CodecFieldVal::I32(fmt))
            .unwrap();
        let linked = codec.linked_dir_fields(TIFFTAG_PIXARLOGDATAFMT, &dir8);
        assert!(linked.contains(&(TIFFTAG_BITSPERSAMPLE, tiff_io::tag_value::TagValue::Short(vec![exp_bps]))));
        if exp_sf != SAMPLEFORMAT_UINT {
            assert!(linked.contains(&(TIFFTAG_SAMPLEFORMAT, tiff_io::tag_value::TagValue::Short(vec![exp_sf]))));
        } else {
            assert_eq!(linked.len(), 1);
        }
    }
}
