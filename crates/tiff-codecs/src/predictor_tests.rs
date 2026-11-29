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
use tiff_core::tags::{PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE, SAMPLEFORMAT_INT, SAMPLEFORMAT_UINT};

#[test]
fn test_predictor_kind_and_constructors() {
    assert_eq!(PredictorKind::default(), PredictorKind::None);
    assert_eq!(PredictorKind::from_u16(1).unwrap(), PredictorKind::None);
    assert_eq!(PredictorKind::from_u16(2).unwrap(), PredictorKind::Horizontal);
    assert_eq!(
        PredictorKind::from_u16(3).unwrap(),
        PredictorKind::FloatingPoint
    );
    assert!(matches!(
        PredictorKind::from_u16(0),
        Err(TiffError::InvalidTagValue {
            tag: TIFFTAG_PREDICTOR,
            ..
        })
    ));
    assert!(matches!(
        PredictorKind::from_u16(4),
        Err(TiffError::InvalidTagValue {
            tag: TIFFTAG_PREDICTOR,
            ..
        })
    ));

    let snap_none = CodecDirSnapshot {
        predictor: 1,
        bits_per_sample: 1,
        samples_per_pixel: 1,
        ..Default::default()
    };
    let ctx_none = PredictorContext::from_snapshot(&snap_none, 8, 1).unwrap();
    assert!(!ctx_none.handles_byte_swap());

    let snap_sep = CodecDirSnapshot {
        predictor: 2,
        bits_per_sample: 16,
        samples_per_pixel: 3,
        planar_config: PLANARCONFIG_SEPARATE,
        is_big_endian: true,
        ..Default::default()
    };
    let ctx_sep = PredictorContext::from_snapshot(&snap_sep, 4, 8).unwrap();
    assert_eq!(ctx_sep.stride, 1);
    assert!(ctx_sep.is_big_endian_file);
    assert!(ctx_sep.handles_byte_swap());

    let snap_zero_spp = CodecDirSnapshot {
        predictor: 2,
        bits_per_sample: 8,
        samples_per_pixel: 0,
        planar_config: PLANARCONFIG_CONTIG,
        ..Default::default()
    };
    let ctx_z = PredictorContext::from_snapshot(&snap_zero_spp, 2, 2).unwrap();
    assert_eq!(ctx_z.stride, 1);

    let chunk = ChunkInfo {
        width: 3,
        rows: 2,
        row_bytes: 12,
        bits_per_sample: 16,
        samples_per_pixel: 2,
        planar_config: PLANARCONFIG_CONTIG,
        is_big_endian: true,
        ..Default::default()
    };
    let ctx_chunk = PredictorContext::from_chunk(2, &chunk).unwrap();
    assert_eq!(ctx_chunk.stride, 2);
    assert_eq!(ctx_chunk.tile_or_strip_row_bytes, 12);

    assert!(PredictorContext::from_snapshot(
        &CodecDirSnapshot {
            predictor: 99,
            bits_per_sample: 8,
            samples_per_pixel: 1,
            ..Default::default()
        },
        4,
        4
    )
    .is_err());
    assert!(PredictorContext::from_chunk(99, &chunk).is_err());
    assert!(PredictorContext::from_chunk(
        2,
        &ChunkInfo {
            row_bytes: u64::MAX,
            ..chunk
        }
    )
    .is_err());
    assert!(PredictorContext::from_chunk(
        2,
        &ChunkInfo {
            bits_per_sample: 4,
            ..chunk
        }
    )
    .is_err());

    // Predictor=3 enforces SAMPLEFORMAT_IEEEFP across from_snapshot, with_sample_format, and from_chunk.
    let snap_fp_bad = CodecDirSnapshot {
        predictor: PREDICTOR_FLOATINGPOINT,
        bits_per_sample: 32,
        samples_per_pixel: 1,
        sample_format: SAMPLEFORMAT_UINT,
        ..Default::default()
    };
    let err_fp_snap = PredictorContext::from_snapshot(&snap_fp_bad, 2, 8).unwrap_err();
    assert!(
        err_fp_snap
            .to_string()
            .contains("Floating point \"Predictor\" not supported with 1 data format"),
        "unexpected err: {err_fp_snap}"
    );
    assert!(PredictorContext::with_sample_format(&snap_fp_bad, 2, 8, SAMPLEFORMAT_INT).is_err());
    assert!(PredictorContext::with_sample_format(&snap_fp_bad, 2, 8, SAMPLEFORMAT_IEEEFP).is_ok());

    let chunk_fp_bad = ChunkInfo {
        width: 2,
        rows: 1,
        row_bytes: 8,
        bits_per_sample: 32,
        samples_per_pixel: 1,
        sample_format: SAMPLEFORMAT_UINT,
        ..Default::default()
    };
    assert!(PredictorContext::from_chunk(PREDICTOR_FLOATINGPOINT, &chunk_fp_bad).is_err());
    let chunk_fp_ok = ChunkInfo {
        sample_format: SAMPLEFORMAT_IEEEFP,
        ..chunk_fp_bad
    };
    assert!(PredictorContext::from_chunk(PREDICTOR_FLOATINGPOINT, &chunk_fp_ok).is_ok());
}

#[test]
fn test_predictor_none_noop_and_validation_errors() {
    let none_ctx = PredictorContext {
        kind: PredictorKind::None,
        stride: 1,
        row_width_pixels: 4,
        bits_per_sample: 1,
        is_big_endian_file: true,
        tile_or_strip_row_bytes: 1,
    };
    let mut tracker = AllocTracker::default();
    let mut data = vec![0xAA, 0x55];
    none_ctx.encode_row(&mut data[..1]).unwrap();
    none_ctx.decode_row(&mut data[..1]).unwrap();
    none_ctx.encode_chunk(&mut data, &mut tracker).unwrap();
    none_ctx.decode_chunk(&mut data, &mut tracker).unwrap();
    assert_eq!(data, vec![0xAA, 0x55]);
    let mut out = Vec::new();
    none_ctx
        .encode_chunk_into(&data, &mut out, &mut tracker)
        .unwrap();
    assert_eq!(out, data);
    tracker.free_vec_bytes(out);

    // Unsupported bit depths for Horizontal (4, 12, 24) and FloatingPoint (8, 12)
    for bad_bps in [1_u16, 4, 12, 24] {
        let bad = PredictorContext {
            kind: PredictorKind::Horizontal,
            stride: 1,
            row_width_pixels: 0,
            bits_per_sample: bad_bps,
            is_big_endian_file: false,
            tile_or_strip_row_bytes: 12,
        };
        assert!(matches!(bad.validate(), Err(TiffError::Unsupported(_))));
    }
    for bad_bps in [8_u16, 12] {
        let bad = PredictorContext {
            kind: PredictorKind::FloatingPoint,
            stride: 1,
            row_width_pixels: 0,
            bits_per_sample: bad_bps,
            is_big_endian_file: false,
            tile_or_strip_row_bytes: 12,
        };
        assert!(matches!(bad.validate(), Err(TiffError::Unsupported(_))));
    }

    // Zero stride / zero row bytes / unaligned row bytes / width mismatch
    let zero_stride = PredictorContext {
        kind: PredictorKind::Horizontal,
        stride: 0,
        row_width_pixels: 0,
        bits_per_sample: 8,
        is_big_endian_file: false,
        tile_or_strip_row_bytes: 4,
    };
    assert!(matches!(
        zero_stride.validate(),
        Err(TiffError::InvalidArgument { .. })
    ));

    let zero_row = PredictorContext {
        stride: 1,
        tile_or_strip_row_bytes: 0,
        ..zero_stride
    };
    assert!(matches!(zero_row.validate(), Err(TiffError::Codec { .. })));

    let unaligned_row = PredictorContext {
        bits_per_sample: 16,
        stride: 2,
        tile_or_strip_row_bytes: 6,
        ..zero_stride
    };
    assert!(matches!(
        unaligned_row.validate(),
        Err(TiffError::Codec { .. })
    ));

    let width_mismatch = PredictorContext {
        bits_per_sample: 16,
        stride: 2,
        row_width_pixels: 3,
        tile_or_strip_row_bytes: 8,
        ..zero_stride
    };
    assert!(matches!(
        width_mismatch.validate(),
        Err(TiffError::Codec { .. })
    ));

    let overflow_width = PredictorContext {
        bits_per_sample: 64,
        stride: 1,
        row_width_pixels: usize::MAX,
        tile_or_strip_row_bytes: 8,
        ..zero_stride
    };
    assert!(matches!(
        overflow_width.validate(),
        Err(TiffError::IntegerOverflow { .. })
    ));

    let overflow_stride = PredictorContext {
        bits_per_sample: 16,
        stride: usize::MAX,
        row_width_pixels: 0,
        tile_or_strip_row_bytes: 2,
        ..zero_stride
    };
    assert!(matches!(
        overflow_stride.validate(),
        Err(TiffError::IntegerOverflow { .. })
    ));

    let valid = PredictorContext {
        kind: PredictorKind::Horizontal,
        stride: 1,
        row_width_pixels: 4,
        bits_per_sample: 8,
        is_big_endian_file: false,
        tile_or_strip_row_bytes: 4,
    };
    assert!(zero_row.decode_row(&mut [1, 2, 3, 4]).is_err());
    assert!(zero_row.encode_row(&mut [1, 2, 3, 4]).is_err());
    assert!(zero_row.decode_chunk(&mut [1, 2, 3, 4], &mut tracker).is_err());
    assert!(zero_row.encode_chunk(&mut [1, 2, 3, 4], &mut tracker).is_err());
    let mut empty_out = Vec::new();
    assert!(zero_row
        .encode_chunk_into(&[1, 2, 3, 4], &mut empty_out, &mut tracker)
        .is_err());

    assert!(valid.decode_row(&mut [1, 2, 3]).is_err());
    assert!(valid.encode_row(&mut [1, 2, 3]).is_err());
    assert!(valid.decode_chunk(&mut [1, 2, 3, 4, 5], &mut tracker).is_err());
    assert!(valid.encode_chunk(&mut [1, 2, 3, 4, 5], &mut tracker).is_err());
    assert!(valid
        .encode_chunk_into(&[1, 2, 3, 4, 5], &mut empty_out, &mut tracker)
        .is_err());

    let fp_valid = PredictorContext {
        kind: PredictorKind::FloatingPoint,
        stride: 1,
        row_width_pixels: 4,
        bits_per_sample: 32,
        is_big_endian_file: false,
        tile_or_strip_row_bytes: 16,
    };
    let mut fp_buf = [0_u8; 16];
    let mut tiny_alloc = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(4));
    assert!(matches!(
        fp_valid.decode_chunk(&mut fp_buf, &mut tiny_alloc),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert!(matches!(
        fp_valid.encode_chunk(&mut fp_buf, &mut tiny_alloc),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    let mut cap_out = Vec::new();
    assert!(matches!(
        fp_valid.encode_chunk_into(&fp_buf, &mut cap_out, &mut tiny_alloc),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // Empty chunk is valid no-op after validation.
    let mut empty = [];
    valid.decode_chunk(&mut empty, &mut tracker).unwrap();
    valid.encode_chunk(&mut empty, &mut tracker).unwrap();
}

#[test]
fn test_horizontal_predictor_8bit_and_multi_row_libtiff_parity() {
    // Exact LibTIFF 4.7.2 probe_deflate outputs:
    // p2_u8_le_spp2: [10, 20, 15, 25, 10, 30] -> [0a, 14, 05, 05, fb, 05]
    let input = [10_u8, 20, 15, 25, 10, 30];
    let expected = [0x0a, 0x14, 0x05, 0x05, 0xfb, 0x05];

    for is_be in [false, true] {
        let ctx = PredictorContext {
            kind: PredictorKind::Horizontal,
            stride: 2,
            row_width_pixels: 3,
            bits_per_sample: 8,
            is_big_endian_file: is_be,
            tile_or_strip_row_bytes: 6,
        };
        let mut buf = input;
        ctx.encode_row(&mut buf).unwrap();
        assert_eq!(buf, expected);
        ctx.decode_row(&mut buf).unwrap();
        assert_eq!(buf, input);
    }

    // p2_u8_2rows: [10, 20, 30, 40, 50, 60, 70, 80] -> [0a, 0a, 0a, 0a, 32, 0a, 0a, 0a]
    let rows_in = [10_u8, 20, 30, 40, 50, 60, 70, 80];
    let rows_exp = [0x0a, 0x0a, 0x0a, 0x0a, 0x32, 0x0a, 0x0a, 0x0a];
    let ctx2 = PredictorContext {
        kind: PredictorKind::Horizontal,
        stride: 1,
        row_width_pixels: 4,
        bits_per_sample: 8,
        is_big_endian_file: false,
        tile_or_strip_row_bytes: 4,
    };
    let mut tracker = AllocTracker::default();
    let mut encoded = Vec::new();
    ctx2.encode_chunk_into(&rows_in, &mut encoded, &mut tracker)
        .unwrap();
    assert_eq!(encoded, rows_exp);
    ctx2.decode_chunk(&mut encoded, &mut tracker).unwrap();
    assert_eq!(encoded, rows_in);
    tracker.free_vec_bytes(encoded);

    // Also exercise specialized stride=3 and stride=4 paths for hor_acc_8 / hor_diff_8.
    for stride in [3_usize, 4] {
        let len = stride * 4;
        let pat: Vec<u8> = (0..len).map(|i| ((i * 29 + 7) & 0xff) as u8).collect();
        let ctx_s = PredictorContext {
            kind: PredictorKind::Horizontal,
            stride,
            row_width_pixels: 4,
            bits_per_sample: 8,
            is_big_endian_file: false,
            tile_or_strip_row_bytes: len,
        };
        let mut buf = pat.clone();
        ctx_s.encode_row(&mut buf).unwrap();
        ctx_s.decode_row(&mut buf).unwrap();
        assert_eq!(buf, pat, "stride={stride} mismatch");
    }
}

#[test]
fn test_horizontal_predictor_16_32_64_le_and_be_libtiff_parity() {
    let mut tracker = AllocTracker::default();

    // 16-bit spp=2: [0x0102, 0x0304, 0x0105, 0x0306, 0x0200, 0x0400]
    let u16_vals = [0x0102_u16, 0x0304, 0x0105, 0x0306, 0x0200, 0x0400];
    let expected_le_16 = [0x02, 0x01, 0x04, 0x03, 0x03, 0x00, 0x02, 0x00, 0xfb, 0x00, 0xfa, 0x00];
    let expected_be_16 = [0x01, 0x02, 0x03, 0x04, 0x00, 0x03, 0x00, 0x02, 0x00, 0xfb, 0x00, 0xfa];

    for host_be in [false, true] {
        let native_16: Vec<u8> = u16_vals
            .iter()
            .flat_map(|v| if host_be { v.to_be_bytes() } else { v.to_le_bytes() })
            .collect();
        for (file_be, exp) in [(false, expected_le_16), (true, expected_be_16)] {
            let ctx = PredictorContext {
                kind: PredictorKind::Horizontal,
                stride: 2,
                row_width_pixels: 3,
                bits_per_sample: 16,
                is_big_endian_file: file_be,
                tile_or_strip_row_bytes: 12,
            };
            let mut buf = native_16.clone();
            ctx.encode_chunk_with_host_endian(&mut buf, &mut tracker, host_be)
                .unwrap();
            assert_eq!(buf, exp);
            ctx.decode_chunk_with_host_endian(&mut buf, &mut tracker, host_be)
                .unwrap();
            assert_eq!(buf, native_16);
        }
    }

    // 32-bit spp=1: [0x11223344, 0x11223355, 0x22334455]
    let u32_vals = [0x1122_3344_u32, 0x1122_3355, 0x2233_4455];
    let expected_le_32 = [
        0x44, 0x33, 0x22, 0x11, 0x11, 0x00, 0x00, 0x00, 0x00, 0x11, 0x11, 0x11,
    ];
    let expected_be_32 = [
        0x11, 0x22, 0x33, 0x44, 0x00, 0x00, 0x00, 0x11, 0x11, 0x11, 0x11, 0x00,
    ];
    for host_be in [false, true] {
        let native_32: Vec<u8> = u32_vals
            .iter()
            .flat_map(|v| if host_be { v.to_be_bytes() } else { v.to_le_bytes() })
            .collect();
        for (file_be, exp) in [(false, expected_le_32), (true, expected_be_32)] {
            let ctx = PredictorContext {
                kind: PredictorKind::Horizontal,
                stride: 1,
                row_width_pixels: 3,
                bits_per_sample: 32,
                is_big_endian_file: file_be,
                tile_or_strip_row_bytes: 12,
            };
            let mut buf = native_32.clone();
            ctx.encode_chunk_with_host_endian(&mut buf, &mut tracker, host_be)
                .unwrap();
            assert_eq!(buf, exp);
            ctx.decode_chunk_with_host_endian(&mut buf, &mut tracker, host_be)
                .unwrap();
            assert_eq!(buf, native_32);
        }
    }

    // 64-bit spp=1: [0x0102030405060708, 0x0102030405060710, 0x0203040506070809]
    let u64_vals = [
        0x0102_0304_0506_0708_u64,
        0x0102_0304_0506_0710,
        0x0203_0405_0607_0809,
    ];
    let expected_le_64 = [
        0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0xf9, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    ];
    let expected_be_64 = [
        0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x08, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0xf9,
    ];
    for host_be in [false, true] {
        let native_64: Vec<u8> = u64_vals
            .iter()
            .flat_map(|v| if host_be { v.to_be_bytes() } else { v.to_le_bytes() })
            .collect();
        for (file_be, exp) in [(false, expected_le_64), (true, expected_be_64)] {
            let ctx = PredictorContext {
                kind: PredictorKind::Horizontal,
                stride: 1,
                row_width_pixels: 3,
                bits_per_sample: 64,
                is_big_endian_file: file_be,
                tile_or_strip_row_bytes: 24,
            };
            let mut buf = native_64.clone();
            ctx.encode_chunk_with_host_endian(&mut buf, &mut tracker, host_be)
                .unwrap();
            assert_eq!(buf, exp);
            ctx.decode_chunk_with_host_endian(&mut buf, &mut tracker, host_be)
                .unwrap();
            assert_eq!(buf, native_64);
        }
    }

    // Also cover direct encode_row / decode_row with host endianness for 16-bit BE file.
    let ctx_row16 = PredictorContext {
        kind: PredictorKind::Horizontal,
        stride: 2,
        row_width_pixels: 3,
        bits_per_sample: 16,
        is_big_endian_file: true,
        tile_or_strip_row_bytes: 12,
    };
    let mut raw_host16: Vec<u8> = u16_vals.iter().flat_map(|v| v.to_ne_bytes()).collect();
    let orig_host16 = raw_host16.clone();
    ctx_row16.encode_row(&mut raw_host16).unwrap();
    assert_eq!(raw_host16, expected_be_16);
    ctx_row16.decode_row(&mut raw_host16).unwrap();
    assert_eq!(raw_host16, orig_host16);
}

#[test]
fn test_floating_point_predictor_f16_f24_f32_f64_libtiff_parity() {
    let mut tracker = AllocTracker::default();

    // Float16 spp=2: [0x3c00, 0x4000, 0x3e00, 0x4200] -> [3c, 40, 02, 02, c2, be, 00, 00]
    let f16_vals = [0x3c00_u16, 0x4000, 0x3e00, 0x4200];
    let f16_exp = [0x3c_u8, 0x40, 0x02, 0x02, 0xc2, 0xbe, 0x00, 0x00];
    for host_be in [false, true] {
        let native: Vec<u8> = f16_vals
            .iter()
            .flat_map(|v| if host_be { v.to_be_bytes() } else { v.to_le_bytes() })
            .collect();
        for file_be in [false, true] {
            let ctx = PredictorContext {
                kind: PredictorKind::FloatingPoint,
                stride: 2,
                row_width_pixels: 2,
                bits_per_sample: 16,
                is_big_endian_file: file_be,
                tile_or_strip_row_bytes: 8,
            };
            let mut buf = native.clone();
            ctx.encode_chunk_with_host_endian(&mut buf, &mut tracker, host_be)
                .unwrap();
            assert_eq!(buf, f16_exp);
            ctx.decode_chunk_with_host_endian(&mut buf, &mut tracker, host_be)
                .unwrap();
            assert_eq!(buf, native);
        }
    }

    // Float24 spp=1: LE words [0x11, 0x22, 0x33, 0x44, 0x55, 0x66] -> [33, 33, bc, 33, bc, 33]
    let f24_le_in = [0x11_u8, 0x22, 0x33, 0x44, 0x55, 0x66];
    let f24_be_in = [0x33_u8, 0x22, 0x11, 0x66, 0x55, 0x44];
    let f24_exp = [0x33_u8, 0x33, 0xbc, 0x33, 0xbc, 0x33];
    for (host_be, native) in [(false, f24_le_in), (true, f24_be_in)] {
        let ctx = PredictorContext {
            kind: PredictorKind::FloatingPoint,
            stride: 1,
            row_width_pixels: 2,
            bits_per_sample: 24,
            is_big_endian_file: host_be,
            tile_or_strip_row_bytes: 6,
        };
        let mut buf = native;
        ctx.encode_chunk_with_host_endian(&mut buf, &mut tracker, host_be)
            .unwrap();
        assert_eq!(buf, f24_exp);
        ctx.decode_chunk_with_host_endian(&mut buf, &mut tracker, host_be)
            .unwrap();
        assert_eq!(buf, native);
    }

    // Also test decode_fp_row_to_file_endian for Float24 (LE and BE files).
    let mut scratch = [0_u8; 6];
    for (file_be, exp_words) in [(false, f24_le_in), (true, f24_be_in)] {
        let ctx = PredictorContext {
            kind: PredictorKind::FloatingPoint,
            stride: 1,
            row_width_pixels: 2,
            bits_per_sample: 24,
            is_big_endian_file: file_be,
            tile_or_strip_row_bytes: 6,
        };
        let mut buf = f24_exp;
        ctx.decode_fp_row_to_file_endian(&mut buf, &mut scratch)
            .unwrap();
        assert_eq!(buf, exp_words);
    }
    let mut hor_buf = [0_u8; 4];
    let mut scratch4 = [0_u8; 4];
    assert!(PredictorContext {
        kind: PredictorKind::Horizontal,
        stride: 1,
        row_width_pixels: 2,
        bits_per_sample: 16,
        is_big_endian_file: false,
        tile_or_strip_row_bytes: 4,
    }
    .decode_fp_row_to_file_endian(&mut hor_buf, &mut scratch4)
    .is_err());
    let fp_ctx = PredictorContext {
        kind: PredictorKind::FloatingPoint,
        stride: 1,
        row_width_pixels: 2,
        bits_per_sample: 24,
        is_big_endian_file: false,
        tile_or_strip_row_bytes: 6,
    };
    assert!(fp_ctx
        .decode_fp_row_to_file_endian(&mut hor_buf, &mut scratch)
        .is_err());
    let mut small_scratch = [0_u8; 2];
    assert!(fp_ctx
        .decode_fp_row_to_file_endian(&mut [0_u8; 6], &mut small_scratch)
        .is_err());

    // Float32 spp=2: [1.0, 2.0, 1.5, 2.5] -> [3f, 40, 00, 00, 41, c0, 40, 20, 40, e0, 00, 00, 00, 00, 00, 00]
    let f32_vals = [1.0_f32, 2.0, 1.5, 2.5];
    let f32_spp2_exp = [
        0x3f_u8, 0x40, 0x00, 0x00, 0x41, 0xc0, 0x40, 0x20, 0x40, 0xe0, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00,
    ];
    let f32_spp1_exp = [
        0x3f_u8, 0x01, 0xff, 0x01, 0x40, 0x80, 0xc0, 0x60, 0xe0, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00,
    ];
    let f32_2rows_exp = [
        0x3f_u8, 0x01, 0x40, 0x80, 0x00, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x40, 0x80, 0x00,
        0x00, 0x00,
    ];
    let f32_native: Vec<u8> = f32_vals.iter().flat_map(|v| v.to_ne_bytes()).collect();
    let ctx_f32_spp2 = PredictorContext {
        kind: PredictorKind::FloatingPoint,
        stride: 2,
        row_width_pixels: 2,
        bits_per_sample: 32,
        is_big_endian_file: true,
        tile_or_strip_row_bytes: 16,
    };
    let mut row_f32 = f32_native.clone();
    ctx_f32_spp2.encode_row(&mut row_f32).unwrap();
    assert_eq!(row_f32, f32_spp2_exp);
    ctx_f32_spp2.decode_row(&mut row_f32).unwrap();
    assert_eq!(row_f32, f32_native);

    let ctx_f32_spp1 = PredictorContext {
        kind: PredictorKind::FloatingPoint,
        stride: 1,
        row_width_pixels: 4,
        bits_per_sample: 32,
        is_big_endian_file: false,
        tile_or_strip_row_bytes: 16,
    };
    let mut row_f32_1 = f32_native.clone();
    ctx_f32_spp1.encode_row(&mut row_f32_1).unwrap();
    assert_eq!(row_f32_1, f32_spp1_exp);
    ctx_f32_spp1.decode_row(&mut row_f32_1).unwrap();
    assert_eq!(row_f32_1, f32_native);

    let f32_2rows_in: Vec<u8> = [1.0_f32, 2.0, 3.0, 4.0]
        .iter()
        .flat_map(|v| v.to_ne_bytes())
        .collect();
    let ctx_f32_2rows = PredictorContext {
        kind: PredictorKind::FloatingPoint,
        stride: 1,
        row_width_pixels: 2,
        bits_per_sample: 32,
        is_big_endian_file: false,
        tile_or_strip_row_bytes: 8,
    };
    let mut buf_2r = f32_2rows_in.clone();
    ctx_f32_2rows.encode_chunk(&mut buf_2r, &mut tracker).unwrap();
    assert_eq!(buf_2r, f32_2rows_exp);
    ctx_f32_2rows.decode_chunk(&mut buf_2r, &mut tracker).unwrap();
    assert_eq!(buf_2r, f32_2rows_in);

    // Float64 spp=1: [1.0, 1.5] -> [3f, 00, b1, 08, 08, 00, ...]
    let f64_vals = [1.0_f64, 1.5];
    let f64_exp = [
        0x3f_u8, 0x00, 0xb1, 0x08, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00,
    ];
    for host_be in [false, true] {
        let native: Vec<u8> = f64_vals
            .iter()
            .flat_map(|v| if host_be { v.to_be_bytes() } else { v.to_le_bytes() })
            .collect();
        let ctx_f64 = PredictorContext {
            kind: PredictorKind::FloatingPoint,
            stride: 1,
            row_width_pixels: 2,
            bits_per_sample: 64,
            is_big_endian_file: false,
            tile_or_strip_row_bytes: 16,
        };
        let mut buf = native.clone();
        ctx_f64
            .encode_chunk_with_host_endian(&mut buf, &mut tracker, host_be)
            .unwrap();
        assert_eq!(buf, f64_exp);
        ctx_f64
            .decode_chunk_with_host_endian(&mut buf, &mut tracker, host_be)
            .unwrap();
        assert_eq!(buf, native);
    }

    // Cover special IEEE-754 bit patterns (-0.0, +inf, -inf, NaN, subnormal) round-trip.
    let special_f32 = [
        f32::from_bits(0x8000_0000),
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::from_bits(0x7fc0_1234),
        f32::from_bits(0x0000_0001),
    ];
    let special_bytes: Vec<u8> = special_f32.iter().flat_map(|v| v.to_ne_bytes()).collect();
    let ctx_special = PredictorContext {
        kind: PredictorKind::FloatingPoint,
        stride: 1,
        row_width_pixels: special_f32.len(),
        bits_per_sample: 32,
        is_big_endian_file: true,
        tile_or_strip_row_bytes: special_f32.len() * 4,
    };
    let mut encoded = Vec::new();
    ctx_special
        .encode_chunk_into(&special_bytes, &mut encoded, &mut tracker)
        .unwrap();
    ctx_special.decode_chunk(&mut encoded, &mut tracker).unwrap();
    assert_eq!(encoded, special_bytes);
    tracker.free_vec_bytes(encoded);

    // Exercise specialized stride=3 and stride=4 FP encode/decode (both LE and BE) + alloc_zeroed_row OOM.
    for stride in [3_usize, 4] {
        for host_be in [false, true] {
            let n_samples = 4 * stride;
            let raw_fp: Vec<u8> = (0..n_samples)
                .flat_map(|i| {
                    let v = (i as f32) * 0.25 + 1.0;
                    if host_be {
                        v.to_be_bytes()
                    } else {
                        v.to_le_bytes()
                    }
                })
                .collect();
            let ctx_fp_s = PredictorContext {
                kind: PredictorKind::FloatingPoint,
                stride,
                row_width_pixels: 4,
                bits_per_sample: 32,
                is_big_endian_file: host_be,
                tile_or_strip_row_bytes: n_samples * 4,
            };
            let mut buf = raw_fp.clone();
            ctx_fp_s
                .encode_chunk_with_host_endian(&mut buf, &mut tracker, host_be)
                .unwrap();
            ctx_fp_s
                .decode_chunk_with_host_endian(&mut buf, &mut tracker, host_be)
                .unwrap();
            assert_eq!(buf, raw_fp);
        }
    }
    assert!(matches!(
        alloc_zeroed_row(usize::MAX),
        Err(TiffError::OutOfMemory { .. })
    ));
}

#[test]
fn test_predictor_alloc_tracker_rollback() {
    // 1. start == 0: allow 16 bytes for encode_chunk_into output, reject 16-byte FP scratch.
    let mut tracker = AllocTracker::new(
        &OpenOptions::new()
            .with_max_single_mem_alloc(64)
            .with_max_cumulated_mem_alloc(20),
    );
    let ctx = PredictorContext {
        kind: PredictorKind::FloatingPoint,
        stride: 1,
        row_width_pixels: 4,
        bits_per_sample: 32,
        is_big_endian_file: false,
        tile_or_strip_row_bytes: 16,
    };
    let input = vec![0_u8; 16];
    let mut out = Vec::new();
    assert!(matches!(
        ctx.encode_chunk_into(&input, &mut out, &mut tracker),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert!(out.is_empty());
    assert_eq!(out.capacity(), 0);
    assert_eq!(tracker.current_cumulated(), 0);

    // Reusing `out` after rollback must still respect tracker accounting (no untracked spare cap).
    let mut tracker_tight = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(8));
    assert!(matches!(
        ctx.encode_chunk_into(&input, &mut out, &mut tracker_tight),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // 2. start > 0: non-empty `out` truncates cleanly to `start` and keeps accurate tracker count.
    let mut tracker2 = AllocTracker::new(
        &OpenOptions::new()
            .with_max_single_mem_alloc(64)
            .with_max_cumulated_mem_alloc(24),
    );
    let mut pre_out = Vec::new();
    tracker2.try_reserve_vec(&mut pre_out, 4, "test").unwrap();
    pre_out.extend_from_slice(&[1, 2, 3, 4]);
    let err = ctx
        .encode_chunk_into(&input, &mut pre_out, &mut tracker2)
        .unwrap_err();
    assert!(matches!(err, TiffError::AllocationLimitExceeded { .. }));
    assert_eq!(pre_out, [1, 2, 3, 4]);
    assert!(tracker2.current_cumulated() <= pre_out.capacity());
}

#[test]
fn test_predictor_row_fp_and_validation_edges() {
    // Exercise `encode_row` / `decode_row` on `PredictorKind::FloatingPoint`,
    // `validate_row_layout` with non-zero `row_width_pixels`, and invalid `decode_fp_row_to_file_endian`.
    let ctx_fp = PredictorContext {
        kind: PredictorKind::FloatingPoint,
        stride: 1,
        row_width_pixels: 4,
        bits_per_sample: 32,
        is_big_endian_file: false,
        tile_or_strip_row_bytes: 16,
    };
    let mut row = Vec::new();
    for v in [1.0_f32, 1.5, -2.25, 0.125] {
        row.extend_from_slice(&v.to_ne_bytes());
    }
    let orig = row.clone();
    ctx_fp.encode_row(&mut row).unwrap();
    ctx_fp.decode_row(&mut row).unwrap();
    assert_eq!(row, orig);

    assert!(ctx_fp.decode_row(&mut [0_u8; 12]).is_err());
    assert!(ctx_fp.encode_row(&mut [0_u8; 12]).is_err());

    let bad_fp_ctx = PredictorContext {
        kind: PredictorKind::FloatingPoint,
        stride: 1,
        row_width_pixels: 4,
        bits_per_sample: 8,
        is_big_endian_file: false,
        tile_or_strip_row_bytes: 4,
    };
    assert!(bad_fp_ctx
        .decode_fp_row_to_file_endian(&mut [0_u8; 4], &mut [0_u8; 4])
        .is_err());
}
