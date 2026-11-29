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
fn test_packbits_libtiff_exact_vectors() {
    let mut tracker = AllocTracker::default();
    let cases: &[(&[u8], &[u8])] = &[
        (&[], &[]),
        (&[42], &[0x00, 42]),
        (&[1, 1, 2, 3], &[0xff, 0x01, 0x01, 0x02, 0x03]),
        (&[1, 1, 2, 2, 3, 3], &[0xff, 0x01, 0xff, 0x02, 0xff, 0x03]),
        (&[1, 2, 2, 3], &[0x03, 0x01, 0x02, 0x02, 0x03]),
        (&[1, 2, 2, 2, 3], &[0x00, 0x01, 0xfe, 0x02, 0x00, 0x03]),
    ];
    for &(plain, expected) in cases {
        let mut enc = Vec::new();
        encode_packbits(plain, &mut enc, &mut tracker).unwrap();
        assert_eq!(enc, expected, "encode mismatch for {plain:?}");
        let mut dec = vec![0_u8; plain.len()];
        assert_eq!(decode_packbits(&enc, &mut dec).unwrap(), plain.len());
        assert_eq!(dec, plain);
    }

    // 130 identical bytes -> [0x81, 0x55, 0xff, 0x55]
    let rep130 = vec![0x55_u8; 130];
    let mut enc130 = Vec::new();
    encode_packbits(&rep130, &mut enc130, &mut tracker).unwrap();
    assert_eq!(enc130, [0x81, 0x55, 0xff, 0x55]);
    let mut dec130 = vec![0_u8; 130];
    assert_eq!(decode_packbits(&enc130, &mut dec130).unwrap(), 130);
    assert_eq!(dec130, rep130);
}

#[test]
fn test_packbits_long_literal_boundaries_and_128_limit() {
    let mut tracker = AllocTracker::default();

    // 128 distinct bytes followed by another byte splits cleanly at 128 literals.
    let mut seq130: Vec<u8> = (0..130_u16).map(|i| (i % 251) as u8).collect();
    let mut enc = Vec::new();
    encode_packbits(&seq130, &mut enc, &mut tracker).unwrap();
    let mut dec = vec![0_u8; seq130.len()];
    assert_eq!(decode_packbits(&enc, &mut dec).unwrap(), seq130.len());
    assert_eq!(dec, seq130);

    // Trigger LiteralRun at exactly byte 128 followed by a 3rd identical byte -> splits at 126 + run(3).
    seq130[126] = 0xAA;
    seq130[127] = 0xAA;
    seq130[128] = 0xAA;
    let mut enc_split = Vec::new();
    encode_packbits(&seq130, &mut enc_split, &mut tracker).unwrap();
    assert_eq!(enc_split[0], 125); // 126 literal bytes
    assert_eq!(enc_split[127], 0xfe); // run of 3
    assert_eq!(enc_split[128], 0xAA);
    let mut dec_split = vec![0_u8; seq130.len()];
    assert_eq!(
        decode_packbits(&enc_split, &mut dec_split).unwrap(),
        seq130.len()
    );
    assert_eq!(dec_split, seq130);

    // Trigger LiteralRun at exactly byte 128 followed by a DIFFERENT byte -> flushes 128 literals cleanly.
    let mut lit128_diff: Vec<u8> = (0..129_u16).map(|i| i as u8).collect();
    lit128_diff[126] = 0xEE;
    lit128_diff[127] = 0xEE;
    lit128_diff[128] = 0x33;
    let mut enc_diff = Vec::new();
    encode_packbits(&lit128_diff, &mut enc_diff, &mut tracker).unwrap();
    assert_eq!(enc_diff[0], 127);
    let mut dec_diff = vec![0_u8; lit128_diff.len()];
    assert_eq!(
        decode_packbits(&enc_diff, &mut dec_diff).unwrap(),
        lit128_diff.len()
    );
    assert_eq!(dec_diff, lit128_diff);

    // Trigger LiteralRun ending with 2 equal bytes followed by distinct byte reaching 128 bytes.
    let mut lit_exact128: Vec<u8> = (0..128_u16).map(|i| i as u8).collect();
    lit_exact128[125] = 0xDD;
    lit_exact128[126] = 0xDD;
    lit_exact128[127] = 0x33;
    let mut enc_ex128 = Vec::new();
    encode_packbits(&lit_exact128, &mut enc_ex128, &mut tracker).unwrap();
    assert_eq!(enc_ex128[0], 127);
    let mut dec_ex128 = vec![0_u8; 128];
    assert_eq!(decode_packbits(&enc_ex128, &mut dec_ex128).unwrap(), 128);
    assert_eq!(dec_ex128, lit_exact128);

    // Trigger LiteralRun ending with 2 equal bytes followed by distinct byte < 128.
    let lit_small = [1_u8, 2, 3, 3, 4];
    let mut enc_small = Vec::new();
    encode_packbits(&lit_small, &mut enc_small, &mut tracker).unwrap();
    assert_eq!(enc_small, [4, 1, 2, 3, 3, 4]);
    let mut dec_small = [0_u8; 5];
    assert_eq!(decode_packbits(&enc_small, &mut dec_small).unwrap(), 5);
    assert_eq!(dec_small, lit_small);
}

#[test]
fn test_packbits_decode_noop_overrun_and_truncated_errors() {
    // -128 (0x80) is strict NO-OP.
    let mut out2 = [0_u8; 2];
    assert_eq!(
        decode_packbits(&[0x80, 0x01, 0xAA, 0xBB, 0x80], &mut out2).unwrap(),
        2
    );
    assert_eq!(out2, [0xAA, 0xBB]);

    // Overrun in replicate run clamps safely to out.len().
    let mut out3 = [0_u8; 3];
    assert_eq!(decode_packbits(&[0xFC, 0x77], &mut out3).unwrap(), 3);
    assert_eq!(out3, [0x77, 0x77, 0x77]);

    // Overrun in literal run clamps safely to out.len().
    assert_eq!(
        decode_packbits(&[0x04, 1, 2, 3, 4, 5], &mut out3).unwrap(),
        3
    );
    assert_eq!(out3, [1, 2, 3]);

    // Truncated stream / truncated run / truncated literal all return Codec errors without panic.
    let mut out4 = [0_u8; 4];
    for malformed in [
        &[][..],
        &[0x80][..],
        &[0xFD][..],
        &[0x03, 1, 2][..],
        &[0x00, 1][..],
    ] {
        assert!(matches!(
            decode_packbits(malformed, &mut out4),
            Err(TiffError::Codec {
                scheme: COMPRESSION_PACKBITS,
                ..
            })
        ));
    }
}

#[test]
fn test_packbits_chunk_row_boundaries_and_codec_trait() {
    let mut tracker = AllocTracker::default();
    let rows_in = [5_u8; 8];
    let mut enc = Vec::new();
    // 2 rows of 4 identical bytes must encode independently per scanline: [fd, 05, fd, 05]
    encode_packbits_chunk(&rows_in, &mut enc, 4, 2, &mut tracker).unwrap();
    assert_eq!(enc, [0xfd, 0x05, 0xfd, 0x05]);

    // Zero-row chunk is no-op; mismatched length or overflow errors cleanly.
    encode_packbits_chunk(&[], &mut enc, 4, 0, &mut tracker).unwrap();
    assert!(matches!(
        encode_packbits_chunk(&[1, 2, 3], &mut enc, 2, 2, &mut tracker),
        Err(TiffError::Codec {
            scheme: COMPRESSION_PACKBITS,
            ..
        })
    ));
    assert!(matches!(
        encode_packbits_chunk(&[1], &mut enc, usize::MAX, 2, &mut tracker),
        Err(TiffError::IntegerOverflow { .. })
    ));

    let mut codec = PackBitsCodec;
    assert_eq!(codec.scheme(), COMPRESSION_PACKBITS);
    assert_eq!(codec.name(), "PackBits");
    assert!(!codec.supports_predictor());
    assert_eq!(codec.clone_codec().scheme(), COMPRESSION_PACKBITS);

    let chunk = ChunkInfo {
        rows: 2,
        row_bytes: 4,
        expected_decoded_bytes: 8,
        ..Default::default()
    };
    let mut codec_enc = Vec::new();
    codec
        .encode_chunk(&rows_in, &mut codec_enc, &chunk, &mut tracker)
        .unwrap();
    assert_eq!(codec_enc, [0xfd, 0x05, 0xfd, 0x05]);
    let mut codec_dec = [0_u8; 8];
    assert_eq!(
        codec
            .decode_chunk(&codec_enc, &mut codec_dec, &chunk, &mut tracker)
            .unwrap(),
        8
    );
    assert_eq!(codec_dec, rows_in);

    // Fallback path when rows == 0 and expected_decoded_bytes == 0.
    let chunk_flat = ChunkInfo::default();
    let mut flat_enc = Vec::new();
    codec
        .encode_chunk(&rows_in, &mut flat_enc, &chunk_flat, &mut tracker)
        .unwrap();
    assert_eq!(flat_enc, [0xf9, 0x05]);
    let mut flat_dec = [0_u8; 8];
    assert_eq!(
        codec
            .decode_chunk(&flat_enc, &mut flat_dec, &chunk_flat, &mut tracker)
            .unwrap(),
        8
    );
    assert_eq!(flat_dec, rows_in);

    // Output buffer smaller than chunk.expected_decoded_bytes errors cleanly.
    let mut too_small = [0_u8; 4];
    assert!(matches!(
        codec.decode_chunk(&codec_enc, &mut too_small, &chunk, &mut tracker),
        Err(TiffError::Codec {
            scheme: COMPRESSION_PACKBITS,
            ..
        })
    ));

    // AllocTracker limit enforcement (both flat and chunked).
    let mut tight = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(3));
    let mut tight_out = Vec::new();
    assert!(matches!(
        encode_packbits(&[1, 2, 3, 4], &mut tight_out, &mut tight),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert!(matches!(
        encode_packbits_chunk(&[1, 2, 3, 4, 5, 6, 7, 8], &mut tight_out, 4, 2, &mut tight),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
}
