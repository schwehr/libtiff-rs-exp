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

#[test]
fn test_dump_msb_and_lsb_roundtrip() {
    let mut tracker = AllocTracker::default();
    let src = [0x12_u8, 0x34, 0x80, 0x01, 0x5A, 0xA5];

    let mut enc_msb = Vec::new();
    encode_dump(&src, &mut enc_msb, FILLORDER_MSB2LSB, &mut tracker).unwrap();
    assert_eq!(enc_msb, src);
    let mut dec_msb = [0_u8; 6];
    assert_eq!(decode_dump(&enc_msb, &mut dec_msb, FILLORDER_MSB2LSB).unwrap(), 6);
    assert_eq!(dec_msb, src);

    let mut enc_lsb = Vec::new();
    encode_dump(&src, &mut enc_lsb, FILLORDER_LSB2MSB, &mut tracker).unwrap();
    assert_eq!(enc_lsb, [0x48, 0x2C, 0x01, 0x80, 0x5A, 0xA5]);
    let mut dec_lsb = [0_u8; 6];
    assert_eq!(decode_dump(&enc_lsb, &mut dec_lsb, FILLORDER_LSB2MSB).unwrap(), 6);
    assert_eq!(dec_lsb, src);

    // Extra trailing bytes in raw input decode exactly out.len() bytes.
    let mut partial = [0_u8; 3];
    assert_eq!(decode_dump(&src, &mut partial, FILLORDER_MSB2LSB).unwrap(), 3);
    assert_eq!(partial, [0x12, 0x34, 0x80]);

    // Empty slice works with zero allocations.
    let mut empty_enc = Vec::new();
    encode_dump(&[], &mut empty_enc, FILLORDER_MSB2LSB, &mut tracker).unwrap();
    assert!(empty_enc.is_empty());
    assert_eq!(decode_dump(&[], &mut [], FILLORDER_MSB2LSB).unwrap(), 0);
}

#[test]
fn test_dump_errors_and_codec_trait() {
    let mut tracker = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(4));

    let mut out = [0_u8; 4];
    assert!(matches!(
        decode_dump(&[1, 2, 3], &mut out, FILLORDER_MSB2LSB),
        Err(TiffError::Codec {
            scheme: COMPRESSION_NONE,
            ..
        })
    ));

    assert!(matches!(
        decode_dump(&[1, 2], &mut out[..2], 99),
        Err(TiffError::InvalidTagValue {
            tag: TIFFTAG_FILLORDER,
            ..
        })
    ));
    let mut enc = Vec::new();
    assert!(matches!(
        encode_dump(&[1, 2], &mut enc, 0, &mut tracker),
        Err(TiffError::InvalidTagValue {
            tag: TIFFTAG_FILLORDER,
            ..
        })
    ));
    assert!(matches!(
        encode_dump(&[1, 2, 3, 4, 5], &mut enc, FILLORDER_MSB2LSB, &mut tracker),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    let mut codec = DumpCodec;
    assert_eq!(codec.scheme(), COMPRESSION_NONE);
    assert_eq!(codec.name(), "None");
    assert!(!codec.supports_predictor());
    let cloned = codec.clone_codec();
    assert_eq!(cloned.scheme(), COMPRESSION_NONE);

    let mut unlimited = AllocTracker::default();
    let chunk = ChunkInfo {
        expected_decoded_bytes: 3,
        fill_order: FILLORDER_LSB2MSB,
        ..Default::default()
    };
    let mut encoded = Vec::new();
    codec
        .encode_chunk(&[0x01, 0x02, 0x03], &mut encoded, &chunk, &mut unlimited)
        .unwrap();
    let mut buf = [0_u8; 4];
    assert_eq!(
        codec
            .decode_chunk(&encoded, &mut buf, &chunk, &mut unlimited)
            .unwrap(),
        3
    );
    assert_eq!(&buf[..3], &[0x01, 0x02, 0x03]);

    // Output buffer smaller than chunk.expected_decoded_bytes errors cleanly.
    let mut tiny = [0_u8; 2];
    assert!(matches!(
        codec.decode_chunk(&encoded, &mut tiny, &chunk, &mut unlimited),
        Err(TiffError::Codec {
            scheme: COMPRESSION_NONE,
            ..
        })
    ));

    // expected_decoded_bytes == 0 decodes to out.len().
    let chunk_zero = ChunkInfo {
        expected_decoded_bytes: 0,
        fill_order: FILLORDER_MSB2LSB,
        ..Default::default()
    };
    let mut exact = [0_u8; 3];
    assert_eq!(
        codec
            .decode_chunk(&[9, 8, 7], &mut exact, &chunk_zero, &mut unlimited)
            .unwrap(),
        3
    );
    assert_eq!(exact, [9, 8, 7]);
}
