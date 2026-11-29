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
fn test_version_and_roundtrip_levels() {
    let ver = libz_version();
    assert!(ver.starts_with('1'), "unexpected zlib version: {ver}");

    let payload: Vec<u8> = (0..5000_usize).map(|i| ((i * 37) ^ (i >> 3)) as u8).collect();
    for level in [
        ZLIB_DEFAULT_COMPRESSION,
        ZLIB_NO_COMPRESSION,
        ZLIB_BEST_SPEED,
        6,
        ZLIB_BEST_COMPRESSION,
    ] {
        let mut tracker = AllocTracker::default();
        let compressed = zlib_compress(&payload, level, &mut tracker).unwrap();
        assert!(compressed.capacity() >= compressed.len());
        assert_eq!(tracker.current_cumulated(), compressed.capacity());

        let mut out = vec![0_u8; payload.len()];
        let n = zlib_decompress_bounded(&compressed, &mut out, 0).unwrap();
        assert_eq!(n, payload.len());
        assert_eq!(out, payload);
        tracker.record_free(compressed.capacity());
        assert_eq!(tracker.current_cumulated(), 0);
    }
}

#[test]
fn test_empty_and_exact_ratio_fit() {
    let mut tracker = AllocTracker::default();
    let compressed = zlib_compress(&[], ZLIB_DEFAULT_COMPRESSION, &mut tracker).unwrap();
    let mut empty_out = [];
    let n = zlib_decompress_bounded(&compressed, &mut empty_out, 0).unwrap();
    assert_eq!(n, 0);

    // Exact capacity fit (trailing Adler32 verified on probe pass with 0 output bytes left).
    let data = vec![0x42_u8; 24];
    let comp24 = zlib_compress(&data, 9, &mut tracker).unwrap();
    let mut exact_out = vec![0_u8; 24];
    let n2 = zlib_decompress_bounded(&comp24, &mut exact_out, 100).unwrap();
    assert_eq!(n2, 24);
    assert_eq!(exact_out, data);

    // Corrupt Adler-32 trailer on exact-fit buffer fails on probe pass with out_avail == 0.
    let mut bad_adler = comp24.clone();
    *bad_adler.last_mut().unwrap() ^= 0xff;
    let mut exact_bad_out = vec![0_u8; 24];
    let err_adler = zlib_decompress_bounded(&bad_adler, &mut exact_bad_out, 100).unwrap_err();
    assert!(matches!(err_adler, TiffError::Codec { scheme: 8, .. }));

    // Truncated Adler-32 trailer on exact-fit buffer with 1-byte input chunking hits Z_OK with out_avail == 0.
    let mut dec_exact = InflateDecoder::new().unwrap();
    let err_trunc_exact = dec_exact
        .decompress_bounded_with_cap(&comp24[..comp24.len() - 1], &mut exact_bad_out, 0, 1)
        .unwrap_err();
    assert!(matches!(err_trunc_exact, TiffError::Codec { scheme: 8, .. }));
    assert!(dec_exact.stream.next_in.is_null());
    assert!(dec_exact.stream.next_out.is_null());
    assert_eq!(dec_exact.stream.avail_in, 0);
    assert_eq!(dec_exact.stream.avail_out, 0);
}

#[test]
fn test_streaming_encoder_decoder_reuse_and_small_chunks() {
    let input: Vec<u8> = (0..20_000_usize).map(|i| (i % 251) as u8).collect();
    let mut tracker = AllocTracker::default();
    let mut enc = DeflateEncoder::new(ZLIB_BEST_SPEED).unwrap();

    // Small output chunk cap + small input chunk cap exercises multi-round dynamic spare-capacity growth & reuse.
    let mut comp1 = vec![0x77_u8; 3];
    enc.compress_into_with_caps(&input, &mut comp1, &mut tracker, 17, 64)
        .unwrap();
    assert_eq!(&comp1[..3], &[0x77, 0x77, 0x77]);
    assert!(enc.stream.next_in.is_null());
    assert!(enc.stream.next_out.is_null());
    assert_eq!(enc.stream.avail_in, 0);
    assert_eq!(enc.stream.avail_out, 0);

    // Reuse encoder via implicit reset.
    let small = b"second payload reused";
    let mut comp2 = Vec::new();
    enc.compress_into(small, &mut comp2, &mut tracker).unwrap();

    let mut dec = InflateDecoder::new().unwrap();
    let mut out1 = vec![0_u8; input.len()];
    assert_eq!(
        dec.decompress_bounded_with_cap(&comp1[3..], &mut out1, 0, 19)
            .unwrap(),
        input.len()
    );
    assert_eq!(out1, input);
    assert!(dec.stream.next_in.is_null());
    assert!(dec.stream.next_out.is_null());
    assert_eq!(dec.stream.avail_in, 0);
    assert_eq!(dec.stream.avail_out, 0);

    // Reuse decoder via implicit reset.
    let mut out2 = vec![0_u8; small.len()];
    assert_eq!(
        dec.decompress_bounded(&comp2, &mut out2, 0).unwrap(),
        small.len()
    );
    assert_eq!(out2, small);

    // Prefix decompression tolerates trailing bytes and overlong streams, while rejecting bombs & truncations.
    let mut trailing = comp2.clone();
    trailing.extend_from_slice(&[0xff, 0x00, 0xaa, 0x55]);
    let mut p_out = vec![0_u8; small.len()];
    assert_eq!(
        dec.decompress_prefix_bounded(&trailing, &mut p_out, 0)
            .unwrap(),
        small.len()
    );
    assert_eq!(&p_out, small);

    let mut short_prefix = vec![0_u8; 8];
    assert_eq!(
        dec.decompress_prefix_bounded(&comp1[3..], &mut short_prefix, 0)
            .unwrap(),
        8
    );
    assert_eq!(&short_prefix, &input[..8]);

    let mut bomb_out = vec![0_u8; 4096];
    let mut zeros_comp = Vec::new();
    enc.compress_into(&vec![0_u8; 4096], &mut zeros_comp, &mut tracker)
        .unwrap();
    assert!(matches!(
        dec.decompress_prefix_bounded(&zeros_comp, &mut bomb_out, 5),
        Err(TiffError::CompressionBomb { .. })
    ));
}

#[test]
fn test_compression_bomb_and_buffer_overflow() {
    let mut tracker = AllocTracker::default();
    let zeros = vec![0_u8; 4096];
    let compressed = zlib_compress(&zeros, 9, &mut tracker).unwrap();
    assert!(compressed.len() < 100);

    // Ratio bomb: max_ratio = 5 caps output well below 4096.
    let mut big_out = vec![0_u8; 4096];
    let err = zlib_decompress_bounded(&compressed, &mut big_out, 5).unwrap_err();
    match err {
        TiffError::CompressionBomb { decoded, limit } => {
            assert_eq!(limit, (compressed.len() as u64) * 5);
            assert_eq!(decoded, limit + 1);
        }
        other => panic!("expected CompressionBomb, got {other:?}"),
    }

    // Buffer too small (within max_ratio, or max_ratio == 0).
    let mut tiny_out = vec![0_u8; 8];
    let err = zlib_decompress_bounded(&compressed, &mut tiny_out, 0).unwrap_err();
    assert!(matches!(err, TiffError::Codec { scheme: 8, .. }));

    let mut empty_out = [];
    let err = zlib_decompress_bounded(&compressed, &mut empty_out, 0).unwrap_err();
    assert!(matches!(err, TiffError::Codec { scheme: 8, .. }));
}

#[test]
fn test_invalid_inputs_and_alloc_limits() {
    // Invalid compression level -> deflateInit_ failure (null msg fallback).
    assert!(matches!(
        DeflateEncoder::new(99),
        Err(TiffError::Codec { scheme: 8, .. })
    ));

    // AllocTracker limit enforcement mid-compression + clean RAII Drop of encoder.
    let opts = OpenOptions::new().with_max_single_mem_alloc(8);
    let mut tracker = AllocTracker::new(&opts);
    let data: Vec<u8> = (0..1024_usize).map(|i| (i * 73) as u8).collect();
    let err = zlib_compress(&data, 6, &mut tracker).unwrap_err();
    assert!(matches!(err, TiffError::AllocationLimitExceeded { .. }));
    assert_eq!(tracker.current_cumulated(), 0);

    // Corrupt zlib header -> Z_DATA_ERROR with non-null zlib msg.
    let mut out = [0_u8; 64];
    let err = zlib_decompress_bounded(&[0x00, 0x00, 0x00, 0x00], &mut out, 0).unwrap_err();
    assert!(matches!(err, TiffError::Codec { scheme: 8, .. }));

    // Valid zlib header + preset FDICT bit (Z_NEED_DICT) -> Codec error.
    let err = zlib_decompress_bounded(&[0x78, 0xbb, 0x00, 0x00, 0x00, 0x01], &mut out, 0)
        .unwrap_err();
    assert!(matches!(err, TiffError::Codec { scheme: 8, .. }));

    // Truncated stream -> Z_BUF_ERROR / truncated stream error.
    let mut unlim = AllocTracker::default();
    let valid = zlib_compress(b"hello world hello world", 6, &mut unlim).unwrap();
    let err = zlib_decompress_bounded(&valid[..valid.len() - 2], &mut out, 0).unwrap_err();
    assert!(matches!(err, TiffError::Codec { scheme: 8, .. }));

    // Empty input -> Z_BUF_ERROR -> Codec error.
    let err = zlib_decompress_bounded(&[], &mut out, 0).unwrap_err();
    assert!(matches!(err, TiffError::Codec { scheme: 8, .. }));

    // Invalid level through zlib_compress covers zlib_compress_into `?` and cleanup.
    let err = zlib_compress(&[1, 2], 99, &mut unlim).unwrap_err();
    assert!(matches!(err, TiffError::Codec { scheme: 8, .. }));

    // Stream with only zlib header (2 bytes) -> truncated Z_OK -> Codec error.
    let err = zlib_decompress_bounded(&valid[..2], &mut out, 0).unwrap_err();
    assert!(matches!(err, TiffError::Codec { scheme: 8, .. }));
}

#[test]
fn test_drop_premature_stream_does_not_panic() {
    // Partially compress and drop encoder before Z_STREAM_END (deflateEnd returns Z_DATA_ERROR, ignored).
    let mut enc = DeflateEncoder::new(6).unwrap();
    let mut out = Vec::new();
    let opts = OpenOptions::new().with_max_cumulated_mem_alloc(1);
    let mut tracker = AllocTracker::new(&opts);
    let big: Vec<u8> = (0..1024_usize).map(|i| (i * 19) as u8).collect();
    let err = enc
        .compress_into_with_caps(&big, &mut out, &mut tracker, 512, 8)
        .unwrap_err();
    assert!(matches!(err, TiffError::AllocationLimitExceeded { .. }));
    assert!(out.is_empty());
    assert!(enc.stream.next_in.is_null());
    assert!(enc.stream.next_out.is_null());
    assert_eq!(enc.stream.avail_in, 0);
    assert_eq!(enc.stream.avail_out, 0);
    assert_eq!(tracker.current_cumulated(), 0);
    drop(enc);

    // Mid-stream OOM truncates partial writes back to `start` without leaving partial compressed bytes.
    let mut enc2 = DeflateEncoder::new(6).unwrap();
    let mut prefixed = vec![0xAB_u8; 4];
    let opts2 = OpenOptions::new().with_max_cumulated_mem_alloc(12);
    let mut tracker2 = AllocTracker::new(&opts2);
    let err2 = enc2
        .compress_into_with_caps(&big, &mut prefixed, &mut tracker2, 512, 8)
        .unwrap_err();
    assert!(matches!(err2, TiffError::AllocationLimitExceeded { .. }));
    assert_eq!(prefixed, vec![0xAB_u8; 4]);
    let mut zvec = Vec::new();
    let err3 = zlib_compress(&big, 6, &mut AllocTracker::new(&opts2)).unwrap_err();
    assert!(matches!(err3, TiffError::AllocationLimitExceeded { .. }));
    let mut t_zero = AllocTracker::new(&OpenOptions::new().with_max_cumulated_mem_alloc(8));
    assert!(enc2
        .compress_into_with_caps(&big, &mut zvec, &mut t_zero, 512, 8)
        .is_err());
    assert!(zvec.is_empty());
    assert_eq!(t_zero.current_cumulated(), 8);
    t_zero.record_free(zvec.capacity());
    assert_eq!(t_zero.current_cumulated(), 0);
    drop(enc2);
}
