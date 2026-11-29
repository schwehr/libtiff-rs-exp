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
fn test_next_literal_row_literal_span_and_rle() {
    // Row 0: literal row (0x00, 0x12, 0x34); Row 1: RLE (0x82, 0x00, 0x01, 0x02, 0x11)
    // Verified against system libtiff.so.6: [0x12, 0x34, 0xa0, 0x00].
    let raw = [0x00_u8, 0x12, 0x34, 0x82, 0x00, 0x01, 0x02, 0x11];
    let mut out = [0xaa_u8; 4];
    assert_eq!(decode_next(&raw, &mut out, 8, 2).unwrap(), 4);
    assert_eq!(out, [0x12, 0x34, 0xa0, 0x00]);

    // RLE spans matching libtiff probe: [0x81, 0x05, 0x03, 0x02, 0xe4] -> [0x80, 0x00, 0x03]
    let mut out12 = [0_u8; 3];
    assert_eq!(
        decode_next(&[0x81, 0x05, 0x03, 0x02, 0xe4], &mut out12, 12, 1).unwrap(),
        3
    );
    assert_eq!(out12, [0x80, 0x00, 0x03]);

    // LITERALSPAN (0x40): BE u16 off=1, len=2 -> [0xff, 0x12, 0x34, 0xff]
    let span_raw = [0x40_u8, 0x00, 0x01, 0x00, 0x02, 0x12, 0x34];
    let mut out_span = [0_u8; 4];
    assert_eq!(decode_next(&span_raw, &mut out_span, 16, 1).unwrap(), 4);
    assert_eq!(out_span, [0xff, 0x12, 0x34, 0xff]);

    // Multi-row RLE overrun clamped per row & non-multiple-of-4 width=5 -> [0xff, 0xc0]
    let raw2 = [0x84_u8, 0xc4, 0x10, 0x84, 0x44, 0x88];
    let mut out2 = [0_u8; 8];
    assert_eq!(decode_next(&raw2, &mut out2, 16, 2).unwrap(), 8);
    assert_eq!(out2, [0xaa, 0xff, 0x00, 0x00, 0xaa, 0x55, 0xaa, 0xaa]);

    let mut out5 = [0xee_u8; 2];
    assert_eq!(decode_next(&[0xc5], &mut out5, 5, 1).unwrap(), 2);
    assert_eq!(out5, [0xff, 0xc0]);

    // Input ending cleanly at a row boundary fills all remaining rows with 0xff (libtiff parity).
    let mut out_eof_row = [0xaa_u8; 6];
    assert_eq!(
        decode_next(&[0x00, 0x12, 0x34], &mut out_eof_row, 8, 3).unwrap(),
        6
    );
    assert_eq!(out_eof_row, [0x12, 0x34, 0xff, 0xff, 0xff, 0xff]);

    let mut out_empty_rows = [0xaa_u8; 2];
    assert_eq!(decode_next(&[], &mut out_empty_rows, 8, 1).unwrap(), 2);
    assert_eq!(out_empty_rows, [0xff, 0xff]);
}

#[test]
fn test_next_error_paths() {
    let mut out = [0_u8; 8];
    assert_eq!(decode_next(&[], &mut out, 4, 0).unwrap(), 0);

    // Invalid dimensions / buffer sizes
    assert!(matches!(
        decode_next(&[], &mut out, 0, 1),
        Err(TiffError::Codec {
            scheme: COMPRESSION_NEXT,
            ..
        })
    ));
    let mut pos = 0;
    assert!(matches!(
        decode_next_row(&[0x00], &mut pos, &mut out, 0),
        Err(TiffError::Codec {
            scheme: COMPRESSION_NEXT,
            ..
        })
    ));
    assert!(matches!(
        decode_next_row(&[], &mut pos, &mut out[..2], 8),
        Err(TiffError::Codec {
            scheme: COMPRESSION_NEXT,
            ..
        })
    ));
    assert!(matches!(
        decode_next(&[], &mut out, u32::MAX, 1),
        Err(TiffError::Codec {
            scheme: COMPRESSION_NEXT,
            ..
        })
    ));
    assert!(matches!(
        decode_next(&[], &mut out, 16, u32::MAX),
        Err(TiffError::Codec {
            scheme: COMPRESSION_NEXT,
            ..
        })
    ));
    assert!(matches!(
        decode_next(&[0x00], &mut out[..1], 8, 1),
        Err(TiffError::Codec {
            scheme: COMPRESSION_NEXT,
            ..
        })
    ));
    let mut pos = 0;
    assert!(matches!(
        decode_next_row(&[0x00], &mut pos, &mut out[..1], 8),
        Err(TiffError::Codec {
            scheme: COMPRESSION_NEXT,
            ..
        })
    ));

    // Truncated opcode / literal row / literal span / RLE / out-of-bounds span
    for bad in [
        &[0x00, 0x11][..],
        &[0x40, 0x00, 0x01][..],
        &[0x40, 0x00, 0x02, 0x00, 0x01, 0xaa][..],
        &[0x40, 0x00, 0x00, 0x00, 0x02, 0xaa][..],
        &[0x81, 0x01, 0x00, 0x00][..],
    ] {
        assert!(
            matches!(
                decode_next(bad, &mut out[..2], 8, 1),
                Err(TiffError::Codec {
                    scheme: COMPRESSION_NEXT,
                    ..
                })
            ),
            "expected error for input {bad:02x?}"
        );
    }
}
