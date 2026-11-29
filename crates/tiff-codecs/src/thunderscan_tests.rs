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

#[test]
fn test_thunderscan_runs_2bit_3bit_raw_and_wrap() {
    // Raw 5, 2-bit deltas (0, +1, -1) -> 5, 6, 5; 2-bit (skip=2, +1, 0) -> 6, 6 => 55 65 66
    let raw1 = [0xc5_u8, 0x40 | (1 << 2) | 3, 0x40 | (2 << 4) | (1 << 2)];
    let mut out1 = [0_u8; 3];
    assert_eq!(decode_thunderscan(&raw1, &mut out1, 6, 1).unwrap(), 3);
    assert_eq!(out1, [0x55, 0x65, 0x66]);

    // 3-bit deltas across all 8 codes including skip=4:
    // 0xc8 -> 8; (0,1)->8,9; (2,3)->11,14; (4=skip,5)->11; (6,7)->9,8; plus initial 0x00 no-op run
    let raw2 = [
        0xc8_u8,
        0x00,
        0x80 | 1,
        0x80 | (2 << 3) | 3,
        0x80 | (4 << 3) | 5,
        0x80 | (6 << 3) | 7,
    ];
    let mut out2 = [0_u8; 4];
    assert_eq!(decode_thunderscan(&raw2, &mut out2, 8, 1).unwrap(), 4);
    assert_eq!(out2, [0x88, 0x9b, 0xeb, 0x98]);

    // Nibble wrap-around: 15 + 1 + 1 + 0 -> 15, 0, 1, 1; 0 - 1 - 1 + 0 -> 0, 15, 14, 14
    let raw_hi = [0xcf_u8, 0x40 | (1 << 4) | (1 << 2)];
    let mut out_hi = [0_u8; 2];
    decode_thunderscan(&raw_hi, &mut out_hi, 4, 1).unwrap();
    assert_eq!(out_hi, [0xf0, 0x11]);

    let raw_lo = [0xc0_u8, 0x40 | (3 << 4) | (3 << 2)];
    let mut out_lo = [0_u8; 2];
    decode_thunderscan(&raw_lo, &mut out_lo, 4, 1).unwrap();
    assert_eq!(out_lo, [0x0f, 0xee]);

    // Initial run without preceding RAW uses last_pixel=0
    let mut out_init = [0xff_u8; 2];
    decode_thunderscan(&[0x04], &mut out_init, 4, 1).unwrap();
    assert_eq!(out_init, [0x00, 0x00]);
}

#[test]
fn test_thunderscan_odd_width_row_reset_and_delta_tail_clamp() {
    // Width=5, 2 rows: trailing odd nibble flushed with 0, second row resets cleanly to byte 0.
    let raw = [0xc5_u8, 0x04, 0xc3, 0x04];
    let mut out = [0xee_u8; 6];
    assert_eq!(decode_thunderscan(&raw, &mut out, 5, 2).unwrap(), 6);
    assert_eq!(out, [0x55, 0x55, 0x50, 0x33, 0x33, 0x30]);

    // 2-bit / 3-bit byte finishing mid-byte at row end stops cleanly without spilling into next row.
    let raw_over = [0xc5_u8, 0x01, 0x40, 0xc3, 0x03];
    let mut out_over = [0_u8; 4];
    assert_eq!(decode_thunderscan(&raw_over, &mut out_over, 4, 2).unwrap(), 4);
    assert_eq!(out_over, [0x55, 0x55, 0x33, 0x33]);

    // Same for 3-bit delta ending on odd width=2 (0xc5 -> 1, 0x81 -> 2 slots, only 1 consumed).
    let raw_3over = [0xc5_u8, 0x80 | (1 << 3) | 2, 0xc2, 0x01];
    let mut out_3over = [0_u8; 2];
    assert_eq!(decode_thunderscan(&raw_3over, &mut out_3over, 2, 2).unwrap(), 2);
    assert_eq!(out_3over, [0x56, 0x22]);
}

#[test]
fn test_thunderscan_error_paths() {
    let mut out = [0_u8; 8];
    assert_eq!(decode_thunderscan(&[], &mut out, 4, 0).unwrap(), 0);

    // Zero widths
    assert!(matches!(
        decode_thunderscan(&[], &mut out, 0, 1),
        Err(TiffError::Codec {
            scheme: COMPRESSION_THUNDERSCAN,
            ..
        })
    ));
    let mut pos = 0;
    assert!(matches!(
        decode_thunderscan_row(&[], &mut pos, &mut out, 0),
        Err(TiffError::Codec {
            scheme: COMPRESSION_THUNDERSCAN,
            ..
        })
    ));

    // Output buffer too small / size overflow
    assert!(matches!(
        decode_thunderscan(&[0xc1], &mut out[..1], 4, 1),
        Err(TiffError::Codec {
            scheme: COMPRESSION_THUNDERSCAN,
            ..
        })
    ));
    assert!(matches!(
        decode_thunderscan(&[], &mut out, u32::MAX, u32::MAX),
        Err(TiffError::Codec {
            scheme: COMPRESSION_THUNDERSCAN,
            ..
        })
    ));
    assert!(matches!(
        decode_thunderscan_row(&[0xc1], &mut pos, &mut out[..1], 4),
        Err(TiffError::Codec {
            scheme: COMPRESSION_THUNDERSCAN,
            ..
        })
    ));

    // Truncated input & run overrun
    assert!(matches!(
        decode_thunderscan(&[0xc5], &mut out, 4, 1),
        Err(TiffError::Codec {
            scheme: COMPRESSION_THUNDERSCAN,
            ..
        })
    ));
    assert!(matches!(
        decode_thunderscan(&[0xc5, 0x3f], &mut out, 4, 1),
        Err(TiffError::Codec {
            scheme: COMPRESSION_THUNDERSCAN,
            ..
        })
    ));
}
