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

fn pack_floats(vals: &[f32], be: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(vals.len() * 4);
    for &v in vals {
        let b = if be {
            v.to_bits().to_be_bytes()
        } else {
            v.to_bits().to_le_bytes()
        };
        out.extend_from_slice(&b);
    }
    out
}

fn unpack_floats(bytes: &[u8], be: bool) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|c| {
            let arr = [c[0], c[1], c[2], c[3]];
            f32::from_bits(if be {
                u32::from_be_bytes(arr)
            } else {
                u32::from_le_bytes(arr)
            })
        })
        .collect()
}

fn unpack_u16s(bytes: &[u8], be: bool) -> Vec<u16> {
    bytes
        .chunks_exact(2)
        .map(|c| {
            let arr = [c[0], c[1]];
            if be {
                u16::from_be_bytes(arr)
            } else {
                u16::from_le_bytes(arr)
            }
        })
        .collect()
}

fn unpack_u32s(bytes: &[u8], be: bool) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|c| {
            let arr = [c[0], c[1], c[2], c[3]];
            if be {
                u32::from_be_bytes(arr)
            } else {
                u32::from_le_bytes(arr)
            }
        })
        .collect()
}

#[test]
fn test_sgilog32_all_formats_and_libtiff_parity() {
    let mut tracker = AllocTracker::default();
    let xyz = [
        0.0_f32, 0.0, 0.0, //
        0.5, 0.6, 0.7, //
        0.5, 0.6, 0.7, //
        1.0, 2.0, 0.5,
    ];
    let in_bytes = pack_floats(&xyz, false);

    let cfg = SgiLogConfig::new(COMPRESSION_SGILOG, PHOTOMETRIC_LOGLUV);
    let mut encoded = Vec::new();
    encode_sgilog(&in_bytes, &mut encoded, 4, 1, &cfg, &mut tracker).unwrap();

    // Matches exact raw stream probed from system libtiff.so.6:
    assert_eq!(
        encoded,
        [
            0x04, 0x00, 0x3f, 0x3f, 0x41, // ch0
            0x04, 0x00, 0x43, 0x43, 0x00, // ch1
            0x04, 0x56, 0x46, 0x46, 0x32, // ch2
            0x04, 0xc2, 0xbe, 0xbe, 0xe3, // ch3
        ]
    );

    // Decode FLOAT (LE and BE)
    for be in [false, true] {
        let dcfg = cfg.clone().with_big_endian(be);
        let mut out_f = vec![0_u8; 4 * 12];
        assert_eq!(
            decode_sgilog(&encoded, &mut out_f, 4, 1, &dcfg, &mut tracker).unwrap(),
            48
        );
        let got = unpack_floats(&out_f, be);
        assert_eq!(&got[0..3], &[0.0, 0.0, 0.0]);
        assert!((got[4] - 0.6).abs() < 0.01);
        assert!((got[10] - 2.0).abs() < 0.02);
    }

    // Decode 8BIT matching libtiff probe: [0,0,0, 136,215,217, 136,215,217, 0,255,106]
    let dcfg8 = cfg.clone().with_data_fmt(SgiLogDataFmt::Bit8);
    let mut out8 = vec![0_u8; 12];
    decode_sgilog(&encoded, &mut out8, 4, 1, &dcfg8, &mut tracker).unwrap();
    assert_eq!(out8, [0, 0, 0, 136, 215, 217, 136, 215, 217, 0, 255, 106]);

    // Decode 16BIT & RAW and re-encode from both (both LE and BE)
    for be in [false, true] {
        let dcfg16 = cfg
            .clone()
            .with_data_fmt(SgiLogDataFmt::Bit16)
            .with_big_endian(be);
        let mut out16 = vec![0_u8; 4 * 6];
        decode_sgilog(&encoded, &mut out16, 4, 1, &dcfg16, &mut tracker).unwrap();
        let s16 = unpack_u16s(&out16, be);
        assert_eq!(&s16[3..6], &[16195, 5634, 15225]);
        assert_eq!(&s16[9..12], &[16640, 4036, 18182]);

        let mut re_enc16 = Vec::new();
        encode_sgilog(&out16, &mut re_enc16, 4, 1, &dcfg16, &mut tracker).unwrap();
        assert_eq!(re_enc16, encoded);
        tracker.free_vec_bytes(re_enc16);

        let dcfg_raw = cfg
            .clone()
            .with_data_fmt(SgiLogDataFmt::Raw)
            .with_big_endian(be);
        let mut out_raw = vec![0_u8; 4 * 4];
        decode_sgilog(&encoded, &mut out_raw, 4, 1, &dcfg_raw, &mut tracker).unwrap();
        let raw_words = unpack_u32s(&out_raw, be);
        assert_eq!(raw_words[1], 0x3f43_46be);
        assert_eq!(raw_words[3], 0x4100_32e3);

        let mut re_enc_raw = Vec::new();
        encode_sgilog(&out_raw, &mut re_enc_raw, 4, 1, &dcfg_raw, &mut tracker).unwrap();
        assert_eq!(re_enc_raw, encoded);
        tracker.free_vec_bytes(re_enc_raw);
    }
    // Exact truncation on SGILOG32 16BIT decode (0x0000_8080 -> [0, 10269, 10269], NOT 10270)
    // and LibTIFF NODITHER bitmask `(u * 410) >> 15 & 0xff` on encode (-100 -> 0xfe, 32767 -> 0x99).
    let edge_raw = pack_u32s(&[0x0000_8080, 0x8000_fe99], false);
    let dcfg32_raw = cfg.clone().with_data_fmt(SgiLogDataFmt::Raw);
    let mut enc_edge = Vec::new();
    encode_sgilog(&edge_raw, &mut enc_edge, 2, 1, &dcfg32_raw, &mut tracker).unwrap();
    let dcfg32_16 = cfg.clone().with_data_fmt(SgiLogDataFmt::Bit16);
    let mut dec_edge16 = vec![0_u8; 2 * 6];
    decode_sgilog(&enc_edge, &mut dec_edge16, 2, 1, &dcfg32_16, &mut tracker).unwrap();
    let u16_edge = unpack_u16s(&dec_edge16, false);
    assert_eq!(&u16_edge[0..3], &[0, 10269, 10269]);

    let neg_16_bytes: Vec<u8> = [0_i16, 10269, 10269, -32768_i16, -100, 32767]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let mut re_enc_edge = Vec::new();
    encode_sgilog(&neg_16_bytes, &mut re_enc_edge, 2, 1, &dcfg32_16, &mut tracker).unwrap();
    let mut re_dec_raw = vec![0_u8; 8];
    decode_sgilog(&re_enc_edge, &mut re_dec_raw, 2, 1, &dcfg32_raw, &mut tracker).unwrap();
    assert_eq!(unpack_u32s(&re_dec_raw, false), [0x0000_8080, 0x8000_fe99]);

    // Also test RanDither 16BIT encode on SGILOG32 & zero-count RLE + overrun clamping.
    let dith32_16 = dcfg32_16.clone().with_encode_mode(SgiLogEncodeMode::RanDither);
    let mut enc_dith32 = Vec::new();
    encode_sgilog(&neg_16_bytes, &mut enc_dith32, 2, 1, &dith32_16, &mut tracker).unwrap();
    let mut dec_dith32 = vec![0_u8; 12];
    decode_sgilog(&enc_dith32, &mut dec_dith32, 2, 1, &dcfg32_16, &mut tracker).unwrap();
    assert_eq!(unpack_u16s(&dec_dith32, false)[3] as i16, -32768);

    // Zero literal count is a tolerated no-op; literal/repeat overruns clamp to row width.
    let rle_lenient = [
        0x00_u8, 0x05, 0x11, 0x22, // ch0: zero noop, literal 5 clamped to w=2 -> [0x11, 0x22]
        0x82, 0x33,                // ch1: repeat 4 clamped to w=2 -> [0x33, 0x33]
        0x00, 0x80, 0x44,          // ch2: zero noop, repeat 2 -> [0x44, 0x44]
        0x02, 0x55, 0x66,          // ch3: literal 2 -> [0x55, 0x66]
    ];
    let mut out_lenient = vec![0_u8; 2 * 4];
    assert_eq!(
        decode_sgilog(&rle_lenient, &mut out_lenient, 2, 1, &dcfg32_raw, &mut tracker).unwrap(),
        8
    );
    assert_eq!(
        unpack_u32s(&out_lenient, false),
        [0x1133_4455, 0x2233_4466]
    );

    tracker.free_vec_bytes(re_enc_edge);
    tracker.free_vec_bytes(enc_dith32);
    tracker.free_vec_bytes(enc_edge);
    tracker.free_vec_bytes(encoded);
    assert_eq!(tracker.current_cumulated(), 0);
}

fn pack_u32s(vals: &[u32], be: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(vals.len() * 4);
    for &v in vals {
        out.extend_from_slice(&if be { v.to_be_bytes() } else { v.to_le_bytes() });
    }
    out
}

#[test]
fn test_sgilog_multi_row_rle_runs_and_long_literals() {
    let mut tracker = AllocTracker::default();
    // 3x2 identical pixels -> per-row RLE repeats of 3 (0x81 = 129 -> 3 repeats).
    let xyz = [0.5_f32, 0.6, 0.7].repeat(6);
    let in_bytes = pack_floats(&xyz, true);
    let cfg = SgiLogConfig::new(COMPRESSION_SGILOG, PHOTOMETRIC_LOGLUV).with_big_endian(true);
    let mut enc = Vec::new();
    encode_sgilog(&in_bytes, &mut enc, 3, 2, &cfg, &mut tracker).unwrap();
    assert_eq!(
        enc,
        [
            0x81, 0x3f, 0x81, 0x43, 0x81, 0x46, 0x81, 0xbe, // row 0
            0x81, 0x3f, 0x81, 0x43, 0x81, 0x46, 0x81, 0xbe, // row 1
        ]
    );
    // Also verify decoder handles 2-byte repeat runs (0x80 = 128 -> 2 repeats).
    let two_rep = [0x80_u8, 0x3f, 0x80, 0x43, 0x80, 0x46, 0x80, 0xbe];
    let mut dec2 = vec![0_u8; 2 * 12];
    decode_sgilog(&two_rep, &mut dec2, 2, 1, &cfg, &mut tracker).unwrap();

    // Long run (> 129) + long non-repeating literal (> 127) via RAW 300 pixels.
    let mut words = Vec::with_capacity(300 * 4);
    for _ in 0..140 {
        words.extend_from_slice(&0x1122_3344_u32.to_le_bytes());
    }
    for i in 0..160_u32 {
        let v = ((i & 0xff) << 24)
            | (((i * 3) & 0xff) << 16)
            | (((i * 5) & 0xff) << 8)
            | ((i * 7) & 0xff);
        words.extend_from_slice(&v.to_le_bytes());
    }
    let raw_cfg = cfg
        .clone()
        .with_data_fmt(SgiLogDataFmt::Raw)
        .with_big_endian(false);
    let mut enc_long = Vec::new();
    encode_sgilog(&words, &mut enc_long, 300, 1, &raw_cfg, &mut tracker).unwrap();
    let mut dec_long = vec![0_u8; words.len()];
    decode_sgilog(&enc_long, &mut dec_long, 300, 1, &raw_cfg, &mut tracker).unwrap();
    assert_eq!(dec_long, words);

    // Mid-literal interrupted by a 3-byte repeat run (exercises break inside literal scan).
    let mixed = [0x1111_1111_u32, 0x2222_2222, 0x2222_2222, 0x2222_2222];
    let mixed_bytes: Vec<u8> = mixed.iter().flat_map(|w| w.to_le_bytes()).collect();
    let mut enc_mixed = Vec::new();
    encode_sgilog(&mixed_bytes, &mut enc_mixed, 4, 1, &raw_cfg, &mut tracker).unwrap();
    let mut dec_mixed = vec![0_u8; mixed_bytes.len()];
    decode_sgilog(&enc_mixed, &mut dec_mixed, 4, 1, &raw_cfg, &mut tracker).unwrap();
    assert_eq!(dec_mixed, mixed_bytes);

    // Tight AllocTracker during RLE encode fails cleanly on both channel alloc and reserve.
    for limit in [1_usize, 16] {
        let opts = OpenOptions::new().with_max_cumulated_mem_alloc(limit);
        let mut tight = AllocTracker::new(&opts);
        let mut o = Vec::new();
        let err = encode_sgilog(&mixed_bytes, &mut o, 4, 1, &raw_cfg, &mut tight).unwrap_err();
        assert!(matches!(err, TiffError::AllocationLimitExceeded { .. }));
        tight.free_vec_bytes(o);
        assert_eq!(tight.current_cumulated(), 0);
    }
}

#[test]
fn test_sgilog24_and_logl_and_dither() {
    let mut tracker = AllocTracker::default();
    let xyz = [0.0_f32, 0.0, 0.0, 0.5, 0.6, 0.7, 1.0, 1.5, 0.5];
    let in_bytes = pack_floats(&xyz, false);

    // SGILOG24 defaults to SGILOGENCODE_RANDITHER matching LibTIFF 4.7.2.
    let cfg24_default = SgiLogConfig::new(COMPRESSION_SGILOG24, PHOTOMETRIC_LOGLUV);
    assert_eq!(cfg24_default.encode_mode, SgiLogEncodeMode::RanDither);
    let cfg24 = cfg24_default.clone().with_encode_mode(SgiLogEncodeMode::NoDither);
    let mut enc24 = Vec::new();
    encode_sgilog(&in_bytes, &mut enc24, 3, 1, &cfg24, &mut tracker).unwrap();
    assert_eq!(enc24.len(), 9);
    // Pixel 0 is (0,0,0) -> LogLuv24 neutral white chrom (0x002fea), pixel 1 -> ~0.6 Y, pixel 2 -> ~1.5 Y.
    assert_eq!(&enc24[0..3], &[0x00, 0x2f, 0xea]);

    // Assert actual decoded values across all 4 formats for SGILOG24!
    let mut out_f = vec![0_u8; 3 * 12];
    decode_sgilog(&enc24, &mut out_f, 3, 1, &cfg24, &mut tracker).unwrap();
    let dec_f = unpack_floats(&out_f, false);
    assert_eq!(&dec_f[0..3], &[0.0, 0.0, 0.0]);
    assert!((dec_f[4] - 0.6).abs() < 0.02);
    assert!((dec_f[7] - 1.5).abs() < 0.03);

    let cfg24_raw = cfg24.clone().with_data_fmt(SgiLogDataFmt::Raw);
    let mut out_raw = vec![0_u8; 3 * 4];
    decode_sgilog(&enc24, &mut out_raw, 3, 1, &cfg24_raw, &mut tracker).unwrap();
    let raw24_words = unpack_u32s(&out_raw, false);
    assert_eq!(raw24_words[0], 0x00_2f_ea);
    let mut re_enc = Vec::new();
    encode_sgilog(&out_raw, &mut re_enc, 3, 1, &cfg24_raw, &mut tracker).unwrap();
    assert_eq!(re_enc, enc24);

    let cfg24_8 = cfg24.clone().with_data_fmt(SgiLogDataFmt::Bit8);
    let mut out_8 = vec![0_u8; 3 * 3];
    decode_sgilog(&enc24, &mut out_8, 3, 1, &cfg24_8, &mut tracker).unwrap();
    assert_eq!(&out_8[0..3], &[0, 0, 0]);
    assert!(out_8[4] > 180 && out_8[8] > 50);

    // Exact Luv24toLuv48 (`((raw >> 12) & 0xffd) + 13314` + truncating UV, fallback UV)
    // and Luv24fromLuv48 (`<=0 -> 0`, `>0x1cf1 -> 0x3ff`, `((l16 - 3314) >> 2)`).
    let raw24_probe = [0x00, 0x10, 0x00, 0x12, 0x34, 0x56, 0x00, 0x3f, 0xff];
    let cfg24_16 = cfg24.clone().with_data_fmt(SgiLogDataFmt::Bit16);
    let mut out24_16 = vec![0_u8; 3 * 6];
    decode_sgilog(&raw24_probe, &mut out24_16, 3, 1, &cfg24_16, &mut tracker).unwrap();
    let s16_24 = unpack_u16s(&out24_16, false);
    assert_eq!(&s16_24[0..3], &[13315, 6972, 8755]);
    assert_eq!(&s16_24[3..6], &[13603, 18345, 16210]);
    assert_eq!(&s16_24[6..9], &[13315, 6898, 15521]);

    let enc16_24_in: Vec<u8> = [0_i16, 0, 0, 5000_i16, 6900, 15522, 16384_i16, 6900, 15522]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let mut enc24_from16 = Vec::new();
    encode_sgilog(&enc16_24_in, &mut enc24_from16, 3, 1, &cfg24_16, &mut tracker).unwrap();
    assert_eq!(
        enc24_from16,
        [0x00, 0x0a, 0xec, 0x69, 0x6f, 0xea, 0xff, 0xef, 0xea]
    );

    // RanDither mode on Float + Bit16
    let dither_cfg = cfg24_default.clone();
    let mut enc_dith = Vec::new();
    encode_sgilog(&in_bytes, &mut enc_dith, 3, 1, &dither_cfg, &mut tracker).unwrap();
    assert_eq!(enc_dith.len(), 9);
    let mut enc_dith16 = Vec::new();
    encode_sgilog(&enc16_24_in, &mut enc_dith16, 3, 1, &cfg24_default.clone().with_data_fmt(SgiLogDataFmt::Bit16), &mut tracker).unwrap();
    assert_eq!(enc_dith16.len(), 9);

    // PHOTOMETRIC_LOGL (1 sample per pixel, 2 RLE channels)
    let y_bytes = pack_floats(&[0.5_f32, 2.0_f32], false);
    let cfg_logl = SgiLogConfig::new(COMPRESSION_SGILOG, PHOTOMETRIC_LOGL);
    let mut enc_logl = Vec::new();
    encode_sgilog(&y_bytes, &mut enc_logl, 2, 1, &cfg_logl, &mut tracker).unwrap();
    assert_eq!(enc_logl, [0x02, 0x3f, 0x41, 0x02, 0x00, 0x00]);

    let mut out_f = vec![0_u8; 8];
    decode_sgilog(&enc_logl, &mut out_f, 2, 1, &cfg_logl, &mut tracker).unwrap();
    let ys = unpack_floats(&out_f, false);
    assert!((ys[0] - 0.5).abs() < 0.01 && (ys[1] - 2.0).abs() < 0.02);

    let cfg_logl16 = cfg_logl.clone().with_data_fmt(SgiLogDataFmt::Bit16);
    let mut out_16 = vec![0_u8; 4];
    decode_sgilog(&enc_logl, &mut out_16, 2, 1, &cfg_logl16, &mut tracker).unwrap();
    assert_eq!(unpack_u16s(&out_16, false), [16128, 16640]);

    let mut re_logl16 = Vec::new();
    encode_sgilog(&out_16, &mut re_logl16, 2, 1, &cfg_logl16, &mut tracker).unwrap();
    assert_eq!(re_logl16, enc_logl);

    let cfg_logl8 = cfg_logl.clone().with_data_fmt(SgiLogDataFmt::Bit8);
    let mut out_8 = vec![0_u8; 2];
    decode_sgilog(&enc_logl, &mut out_8, 2, 1, &cfg_logl8, &mut tracker).unwrap();
    assert_eq!(out_8, [0xb5, 0xff]);
}

#[test]
fn test_sgilog_vset_vget_and_errors() {
    let mut cfg = SgiLogConfig::new(COMPRESSION_SGILOG, PHOTOMETRIC_LOGLUV);
    assert_eq!(cfg.vget_field(999), None);
    assert!(!cfg.vset_field(999, &CodecFieldVal::I32(0)).unwrap());

    for fmt in [
        SGILOGDATAFMT_FLOAT,
        SGILOGDATAFMT_16BIT,
        SGILOGDATAFMT_RAW,
        SGILOGDATAFMT_8BIT,
    ] {
        assert!(cfg
            .vset_field(TIFFTAG_SGILOGDATAFMT, &CodecFieldVal::I32(fmt))
            .unwrap());
        assert_eq!(
            cfg.vget_field(TIFFTAG_SGILOGDATAFMT),
            Some(CodecFieldVal::I32(fmt))
        );
    }
    for enc_mode in [SGILOGENCODE_NODITHER, SGILOGENCODE_RANDITHER] {
        assert!(cfg
            .vset_field(TIFFTAG_SGILOGENCODE, &CodecFieldVal::I32(enc_mode))
            .unwrap());
        assert_eq!(
            cfg.vget_field(TIFFTAG_SGILOGENCODE),
            Some(CodecFieldVal::I32(enc_mode))
        );
    }
    cfg.data_fmt = SgiLogDataFmt::Bit16;

    // Invalid tag payloads
    assert!(cfg
        .vset_field(TIFFTAG_SGILOGDATAFMT, &CodecFieldVal::U16(1))
        .is_err());
    assert!(cfg
        .vset_field(TIFFTAG_SGILOGDATAFMT, &CodecFieldVal::I32(99))
        .is_err());
    assert!(cfg
        .vset_field(TIFFTAG_SGILOGENCODE, &CodecFieldVal::U16(1))
        .is_err());
    assert!(cfg
        .vset_field(TIFFTAG_SGILOGENCODE, &CodecFieldVal::I32(99))
        .is_err());

    let mut tracker = AllocTracker::default();
    let mut out = vec![0_u8; 64];

    // Zero rows -> Ok(0) / Ok(())
    assert_eq!(decode_sgilog(&[], &mut out, 2, 0, &cfg, &mut tracker).unwrap(), 0);
    let mut enc = Vec::new();
    encode_sgilog(&[], &mut enc, 2, 0, &cfg, &mut tracker).unwrap();

    // Zero width & overflow & small buffers (both decode and encode)
    assert!(decode_sgilog(&[], &mut out, 0, 1, &cfg, &mut tracker).is_err());
    assert!(encode_sgilog(&[], &mut enc, 0, 1, &cfg, &mut tracker).is_err());
    assert!(decode_sgilog(&[], &mut out, u32::MAX, u32::MAX, &cfg, &mut tracker).is_err());
    assert!(encode_sgilog(&[], &mut enc, u32::MAX, u32::MAX, &cfg, &mut tracker).is_err());
    assert!(decode_sgilog(&[], &mut out[..2], 2, 1, &cfg, &mut tracker).is_err());
    assert!(encode_sgilog(&[0_u8; 2], &mut enc, 2, 1, &cfg, &mut tracker).is_err());
    let bad_enc_cfg = SgiLogConfig::new(1, PHOTOMETRIC_LOGLUV);
    assert!(encode_sgilog(&[], &mut enc, 2, 1, &bad_enc_cfg, &mut tracker).is_err());

    // Unsupported schemes / photometrics / formats
    let bad_scheme = SgiLogConfig::new(1, PHOTOMETRIC_LOGLUV);
    assert!(bad_scheme.user_bytes_per_pixel(false).is_err());
    let bad_photo = SgiLogConfig::new(COMPRESSION_SGILOG, 2);
    assert!(bad_photo.user_bytes_per_pixel(false).is_err());
    let bad_24_logl = SgiLogConfig::new(COMPRESSION_SGILOG24, PHOTOMETRIC_LOGL);
    assert!(bad_24_logl.user_bytes_per_pixel(false).is_err());
    let bad_logl_raw = SgiLogConfig::new(COMPRESSION_SGILOG, PHOTOMETRIC_LOGL)
        .with_data_fmt(SgiLogDataFmt::Raw);
    assert!(bad_logl_raw.user_bytes_per_pixel(false).is_err());
    let bad_8bit_enc = cfg.clone().with_data_fmt(SgiLogDataFmt::Bit8);
    assert!(bad_8bit_enc.user_bytes_per_pixel(true).is_err());

    // SGILOG24 truncated input & overflow
    let cfg24 = SgiLogConfig::new(COMPRESSION_SGILOG24, PHOTOMETRIC_LOGLUV);
    assert!(decode_sgilog(&[0_u8; 2], &mut out, 1, 1, &cfg24, &mut tracker).is_err());
    let huge_24 = vec![0_u8; 0];
    assert!(decode_sgilog(&huge_24, &mut out, 1_000_000_000, 1, &cfg24, &mut tracker).is_err());

    // Corrupt SGILog RLE streams
    for bad in [
        &[][..],                // truncated header
        &[0x00][..],            // zero literal count followed by EOF
        &[0x02, 0x01][..],      // truncated literal payload
        &[0x80][..],            // truncated repeat byte
    ] {
        assert!(decode_sgilog(bad, &mut out, 2, 1, &cfg, &mut tracker).is_err());
    }
    assert!(checked_mul_err(usize::MAX, 2, COMPRESSION_SGILOG, "overflow").is_err());

    // AllocTracker limit rejects encode/decode cleanly without leak
    let tight = OpenOptions::new().with_max_single_mem_alloc(4);
    let mut tight_tracker = AllocTracker::new(&tight);
    assert!(decode_sgilog(&[0x80, 0x00], &mut out, 2, 1, &cfg, &mut tight_tracker).is_err());
    let float_in = pack_floats(&[0.0; 6], false);
    assert!(encode_sgilog(&float_in, &mut enc, 2, 1, &cfg, &mut tight_tracker).is_err());
    assert!(encode_sgilog(&float_in, &mut enc, 2, 1, &cfg24, &mut tight_tracker).is_err());

    // SgiLogCodec::linked_dir_fields parity.
    let mut codec = SgiLogCodec::log32();
    let dir16 = CodecDirSnapshot {
        compression: COMPRESSION_SGILOG,
        bits_per_sample: 16,
        sample_format: SAMPLEFORMAT_INT,
        ..Default::default()
    };
    assert!(codec
        .linked_dir_fields(TIFFTAG_SGILOGENCODE, &dir16)
        .is_empty());
    codec
        .vset_field(
            TIFFTAG_SGILOGDATAFMT,
            CodecFieldVal::I32(SGILOGDATAFMT_16BIT),
        )
        .unwrap();
    assert!(codec
        .linked_dir_fields(TIFFTAG_SGILOGDATAFMT, &dir16)
        .is_empty());
    for (fmt, exp_bps, exp_sf) in [
        (SGILOGDATAFMT_FLOAT, 32_u16, SAMPLEFORMAT_IEEEFP),
        (SGILOGDATAFMT_RAW, 32, SAMPLEFORMAT_UINT),
        (SGILOGDATAFMT_8BIT, 8, SAMPLEFORMAT_UINT),
    ] {
        codec
            .vset_field(TIFFTAG_SGILOGDATAFMT, CodecFieldVal::I32(fmt))
            .unwrap();
        assert_eq!(
            codec.linked_dir_fields(TIFFTAG_SGILOGDATAFMT, &dir16),
            vec![
                (
                    TIFFTAG_BITSPERSAMPLE,
                    tiff_io::tag_value::TagValue::Short(vec![exp_bps]),
                ),
                (
                    TIFFTAG_SAMPLEFORMAT,
                    tiff_io::tag_value::TagValue::Short(vec![exp_sf]),
                ),
            ]
        );
    }
}
