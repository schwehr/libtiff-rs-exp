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
use tiff_core::tags::{SAMPLEFORMAT_IEEEFP, SAMPLEFORMAT_UINT};
use tiff_io::codec_hooks::NoopCodecIoContext;

fn encode_lsb_compat_stream(data: &[u8], include_eoi: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut bitbuf = 0_u32;
    let mut bits = 0_u8;
    let mut put = |code: u16, nb: u8| {
        bitbuf |= u32::from(code) << bits;
        bits += nb;
        while bits >= 8 {
            out.push((bitbuf & 0xff) as u8);
            bitbuf >>= 8;
            bits -= 8;
        }
    };

    let mut nbits = 9_u8;
    let mut maxcode = 511_u16;
    let mut free_ent = 258_u16;
    let mut dict = std::collections::HashMap::<(u16, u8), u16>::new();

    put(CODE_CLEAR, nbits);
    if !data.is_empty() {
        let mut ent = u16::from(data[0]);
        for &b in &data[1..] {
            if let Some(&next) = dict.get(&(ent, b)) {
                ent = next;
            } else {
                put(ent, nbits);
                if free_ent <= 4095 {
                    dict.insert((ent, b), free_ent);
                    free_ent += 1;
                    if free_ent > maxcode + 1 && nbits < 12 {
                        nbits += 1;
                        maxcode = (1_u16 << nbits) - 1;
                    } else if free_ent > 4095 {
                        put(CODE_CLEAR, nbits);
                        dict.clear();
                        free_ent = 258;
                        nbits = 9;
                        maxcode = 511;
                    }
                }
                ent = u16::from(b);
            }
        }
        put(ent, nbits);
    }
    if include_eoi {
        put(CODE_EOI, nbits);
    }
    if bits > 0 {
        out.push((bitbuf & 0xff) as u8);
    }
    out
}

#[test]
fn test_lzw_libtiff_exact_vectors_and_empty() {
    let mut tracker = AllocTracker::default();

    // Exact LibTIFF 4.7.2 probe_libtiff output for [7, 7, 7, 8, 8, 7, 7, 6, 6, 6]
    let simple = [7_u8, 7, 7, 8, 8, 7, 7, 6, 6, 6];
    let expected = [
        0x80_u8, 0x01, 0xe0, 0x40, 0x80, 0x44, 0x08, 0x0d, 0x07, 0x80, 0x80,
    ];
    let mut enc = Vec::new();
    encode_lzw(&simple, &mut enc, &mut tracker).unwrap();
    assert_eq!(enc, expected);

    let mut dec = [0_u8; 10];
    assert_eq!(decode_lzw(&enc, &mut dec).unwrap(), 10);
    assert_eq!(dec, simple);

    // Empty input round-trip ([CLEAR, EOI] -> 0 bytes)
    let mut enc_empty = Vec::new();
    encode_lzw(&[], &mut enc_empty, &mut tracker).unwrap();
    assert_eq!(enc_empty, [0x80, 0x40, 0x40]);
    assert_eq!(decode_lzw(&enc_empty, &mut []).unwrap(), 0);
    let mut unused = [0_u8; 4];
    assert_eq!(decode_lzw(&enc_empty, &mut unused).unwrap(), 0);
    assert_eq!(decode_lzw_msb(&enc_empty, &mut []).unwrap(), 0);
    assert_eq!(decode_lzw_compat(&enc_empty, &mut []).unwrap(), 0);
}

#[test]
fn test_lzw_multi_bitwidth_dictionary_reset_and_kwkwk() {
    let mut tracker = AllocTracker::default();

    // Exact 16000-byte deterministic pseudo-random data from probe_lzw_det (triggers 9->10->11->12
    // early-change transitions and 4x CLEAR resets at 4094).
    let mut rng = 0x1234_5678_u32;
    let data: Vec<u8> = (0..16_000)
        .map(|_| {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (rng >> 24) as u8
        })
        .collect();

    let mut enc = Vec::new();
    encode_lzw(&data, &mut enc, &mut tracker).unwrap();
    // Matches probe_lzw raw size = 21867 from /usr/lib/x86_64-linux-gnu/libtiff.so.6!
    assert_eq!(enc.len(), 21867);

    let mut dec = vec![0_u8; data.len()];
    assert_eq!(decode_lzw(&enc, &mut dec).unwrap(), data.len());
    assert_eq!(dec, data);

    // Explicitly exercise KwKwK case (e.g. "abababa" / repeated runs of single byte).
    let kwkwk = vec![0x41_u8; 64];
    let mut enc_k = Vec::new();
    encode_lzw(&kwkwk, &mut enc_k, &mut tracker).unwrap();
    let mut dec_k = vec![0_u8; kwkwk.len()];
    assert_eq!(decode_lzw(&enc_k, &mut dec_k).unwrap(), kwkwk.len());
    assert_eq!(dec_k, kwkwk);

    // Exact LZWPostEncode EOI code-width parity vs libtiff.so.6:
    // (a) 254 distinct consecutive pairs advance free_ent 511 -> 512 before EOI (10-bit EOI, tail d001f8008080).
    let mut pairs_254 = Vec::with_capacity(254);
    let mut cur = 0_u8;
    let mut seen = [[false; 256]; 256];
    pairs_254.push(cur);
    while pairs_254.len() < 254 {
        for nxt in 0..=255_u8 {
            if !seen[usize::from(cur)][usize::from(nxt)] {
                seen[usize::from(cur)][usize::from(nxt)] = true;
                pairs_254.push(nxt);
                cur = nxt;
                break;
            }
        }
    }
    let mut enc_254 = Vec::new();
    encode_lzw(&pairs_254, &mut enc_254, &mut tracker).unwrap();
    assert_eq!(enc_254.len(), 289);
    assert_eq!(&enc_254[enc_254.len() - 6..], &[0xd0, 0x01, 0xf8, 0x00, 0x80, 0x80]);
    let mut dec_254 = vec![0_u8; 254];
    assert_eq!(decode_lzw(&enc_254, &mut dec_254).unwrap(), 254);
    assert_eq!(dec_254, pairs_254);

    // (b) 3942 bytes of LCG(0x1234_5678) ends at free_ent == 4093; PostEncode bumps to 4094,
    // emits 12-bit CLEAR + 9-bit EOI (matching libtiff len=5407 & tail 61fe05a0e4201010).
    let mut rng_post = 0x1234_5678_u32;
    let data_4094: Vec<u8> = (0..3942)
        .map(|_| {
            rng_post = rng_post.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (rng_post >> 24) as u8
        })
        .collect();
    let mut enc_4094 = Vec::new();
    encode_lzw(&data_4094, &mut enc_4094, &mut tracker).unwrap();
    assert_eq!(enc_4094.len(), 5407);
    assert_eq!(
        &enc_4094[enc_4094.len() - 8..],
        &[0x61, 0xfe, 0x05, 0xa0, 0xe4, 0x20, 0x10, 0x10]
    );
    let mut dec_4094 = vec![0_u8; data_4094.len()];
    assert_eq!(decode_lzw(&enc_4094, &mut dec_4094).unwrap(), data_4094.len());
    assert_eq!(dec_4094, data_4094);
}

#[test]
fn test_lzw_compat_lsb_auto_detect_and_full_table() {
    assert!(!is_legacy_lsb_lzw(&[]));
    assert!(!is_legacy_lsb_lzw(&[0x80, 0x00]));
    assert!(is_legacy_lsb_lzw(&[0x00, 0x83]));

    // Known LibTIFF 3.x vector for [0x41, 0x41, 0x41]
    let compat_raw = [0x00_u8, 0x83, 0x04, 0x09, 0x12, 0x10];
    let mut out3 = [0_u8; 3];
    let (n, is_compat) = decode_lzw_with_diag(&compat_raw, &mut out3).unwrap();
    assert_eq!(n, 3);
    assert!(is_compat);
    assert_eq!(out3, [0x41, 0x41, 0x41]);

    // 16000-byte LSB non-early-change stream across 9->10->11->12 bits and CLEAR resets.
    let mut rng = 0x1234_5678_u32;
    let data: Vec<u8> = (0..16_000)
        .map(|_| {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (rng >> 24) as u8
        })
        .collect();
    let compat_big = encode_lsb_compat_stream(&data, true);
    let mut dec = vec![0_u8; data.len()];
    let (got, was_compat) = decode_lzw_with_diag(&compat_big, &mut dec).unwrap();
    assert!(was_compat);
    assert_eq!(got, data.len());
    assert_eq!(dec, data);

    // Also test frozen full 4096-entry table decoding without CLEAR in compat mode.
    let mut frozen_stream_data = Vec::with_capacity(6000);
    for i in 0..6000_usize {
        frozen_stream_data.push(((i * 37) ^ (i >> 4)) as u8);
    }
    // Build a compat stream that freezes at 4096 without emitting CLEAR.
    let mut frozen_raw = Vec::new();
    let mut bitbuf = 0_u32;
    let mut bits = 0_u8;
    let mut put = |code: u16, nb: u8| {
        bitbuf |= u32::from(code) << bits;
        bits += nb;
        while bits >= 8 {
            frozen_raw.push((bitbuf & 0xff) as u8);
            bitbuf >>= 8;
            bits -= 8;
        }
    };
    let mut nbits = 9_u8;
    let mut maxcode = 511_u16;
    let mut free_ent = 258_u16;
    let mut dict = std::collections::HashMap::<(u16, u8), u16>::new();
    put(CODE_CLEAR, nbits);
    let mut ent = u16::from(frozen_stream_data[0]);
    for &b in &frozen_stream_data[1..] {
        if let Some(&next) = dict.get(&(ent, b)) {
            ent = next;
        } else {
            put(ent, nbits);
            if free_ent < 4096 {
                dict.insert((ent, b), free_ent);
                free_ent += 1;
                if free_ent > maxcode + 1 && nbits < 12 {
                    nbits += 1;
                    maxcode = (1_u16 << nbits) - 1;
                }
            }
            ent = u16::from(b);
        }
    }
    put(ent, nbits);
    put(CODE_EOI, nbits);
    if bits > 0 {
        frozen_raw.push((bitbuf & 0xff) as u8);
    }
    let mut frozen_dec = vec![0_u8; frozen_stream_data.len()];
    assert_eq!(
        decode_lzw(&frozen_raw, &mut frozen_dec).unwrap(),
        frozen_stream_data.len()
    );
    assert_eq!(frozen_dec, frozen_stream_data);

    // Also test frozen full 4096-entry table decoding without CLEAR in standard MSB early-change mode.
    let mut msb_frozen = Vec::new();
    let mut msb_buf = 0_u64;
    let mut msb_bits = 0_u8;
    let mut put_msb = |code: u16, nb: u8| {
        msb_buf = (msb_buf << nb) | u64::from(code);
        msb_bits += nb;
        while msb_bits >= 8 {
            msb_bits -= 8;
            msb_frozen.push((msb_buf >> msb_bits) as u8);
        }
    };
    nbits = 9;
    maxcode = 511;
    free_ent = 258;
    dict.clear();
    put_msb(CODE_CLEAR, nbits);
    let mut msb_ent = u16::from(frozen_stream_data[0]);
    for &b in &frozen_stream_data[1..] {
        if let Some(&next) = dict.get(&(msb_ent, b)) {
            msb_ent = next;
        } else {
            put_msb(msb_ent, nbits);
            if free_ent < 4096 {
                dict.insert((msb_ent, b), free_ent);
                free_ent += 1;
                if free_ent > maxcode && nbits < 12 {
                    nbits += 1;
                    maxcode = (1_u16 << nbits) - 1;
                }
            }
            msb_ent = u16::from(b);
        }
    }
    put_msb(msb_ent, nbits);
    put_msb(CODE_EOI, nbits);
    if msb_bits > 0 {
        msb_frozen.push((msb_buf << (8 - msb_bits)) as u8);
    }
    let mut msb_frozen_dec = vec![0_u8; frozen_stream_data.len()];
    assert_eq!(
        decode_lzw_msb(&msb_frozen, &mut msb_frozen_dec).unwrap(),
        frozen_stream_data.len()
    );
    assert_eq!(msb_frozen_dec, frozen_stream_data);
}

#[test]
fn test_lzw_early_eoi_overrun_truncated_and_crafted_table_guards() {
    // Early EOI returns actual bytes decoded without failing or writing past out.
    // CLEAR (256), 0x41, 0x42, EOI (257) -> [0x80, 0x10, 0x48, 0x50, 0x10]
    let early_eoi = [0x80_u8, 0x10, 0x48, 0x50, 0x10];
    let mut out4 = [0xEE_u8; 4];
    assert_eq!(decode_lzw(&early_eoi, &mut out4).unwrap(), 2);
    assert_eq!(out4, [0x41, 0x42, 0xEE, 0xEE]);

    // Output overrun (both normal entry and KwKwK entry) clamps cleanly to out.len().
    let expected_10 = [
        0x80_u8, 0x01, 0xe0, 0x40, 0x80, 0x44, 0x08, 0x0d, 0x07, 0x80, 0x80,
    ];
    let mut out5 = [0_u8; 5];
    assert_eq!(decode_lzw(&expected_10, &mut out5).unwrap(), 5);
    assert_eq!(out5, [7, 7, 7, 8, 8]);

    let mut tracker = AllocTracker::default();
    let mut enc_kw = Vec::new();
    encode_lzw(&[0x41; 16], &mut enc_kw, &mut tracker).unwrap();
    let mut out2 = [0_u8; 2];
    assert_eq!(decode_lzw(&enc_kw, &mut out2).unwrap(), 2);
    assert_eq!(out2, [0x41, 0x41]);

    // Truncated stream without EOI and empty inputs error cleanly.
    let mut out8 = [0_u8; 8];
    assert!(matches!(
        decode_lzw_msb(&[], &mut out8),
        Err(TiffError::Codec {
            scheme: COMPRESSION_LZW,
            ..
        })
    ));
    assert!(matches!(
        decode_lzw_compat(&[], &mut out8),
        Err(TiffError::Codec {
            scheme: COMPRESSION_LZW,
            ..
        })
    ));
    assert!(matches!(
        decode_lzw_msb(&[0x80], &mut out8),
        Err(TiffError::Codec {
            scheme: COMPRESSION_LZW,
            ..
        })
    ));
    assert!(matches!(
        decode_lzw_compat(&[0x00, 0x83], &mut out8),
        Err(TiffError::Codec {
            scheme: COMPRESSION_LZW,
            ..
        })
    ));
    assert!(matches!(
        decode_lzw_with_diag(&[0x00, 0x83], &mut out8),
        Err(TiffError::Codec {
            scheme: COMPRESSION_LZW,
            ..
        })
    ));
    let trunc = [0x80_u8, 0x10, 0x48, 0x40]; // CLEAR, 'A', 'B', no EOI
    assert!(matches!(
        decode_lzw(&trunc, &mut out8),
        Err(TiffError::Codec {
            scheme: COMPRESSION_LZW,
            ..
        })
    ));

    // Missing initial CLEAR code
    assert!(matches!(
        decode_lzw(&[0x12, 0x34], &mut out8[..1]),
        Err(TiffError::Codec {
            scheme: COMPRESSION_LZW,
            ..
        })
    ));

    // Invalid code immediately after CLEAR (>= 258): CLEAR (256), 258
    // 100000000 100000010 -> 10000000 01000000 10000000 -> [0x80, 0x40, 0x80]
    assert!(matches!(
        decode_lzw(&[0x80, 0x40, 0x80], &mut out8),
        Err(TiffError::Codec {
            scheme: COMPRESSION_LZW,
            ..
        })
    ));

    // Out-of-range code > free_ent after valid first code: CLEAR (256), 0x41, 300
    // 100000000 001000001 100101100 -> 10000000 00010000 01100101 10000000
    assert!(matches!(
        decode_lzw(&[0x80, 0x10, 0x65, 0x80], &mut out8),
        Err(TiffError::Codec {
            scheme: COMPRESSION_LZW,
            ..
        })
    ));

    // Direct emit_chain safety checks + partial buffer clamp (`pos < rem` false arm).
    let mut bad_table = build_base_table();
    let mut scratch = [0_u8; 4];
    assert!(emit_chain(&bad_table, 4096, 1, &mut scratch).is_err());
    assert!(emit_chain(&bad_table, 300, 1, &mut scratch).is_err());
    bad_table[258] = LzwEntry {
        prefix: 0x41,
        first_byte: 0x41,
        last_byte: 0x42,
        len: 2,
    };
    bad_table[259] = LzwEntry {
        prefix: 258,
        first_byte: 0x41,
        last_byte: 0x43,
        len: 3,
    };
    let mut partial = [0_u8; 2];
    emit_chain(&bad_table, 259, 3, &mut partial).unwrap();
    assert_eq!(partial, [0x41, 0x42]);
    bad_table[300] = LzwEntry {
        prefix: 300,
        first_byte: 1,
        last_byte: 1,
        len: 2,
    };
    assert!(emit_chain(&bad_table, 300, 2, &mut scratch).is_err());

    // Truncated prefixes & deterministic bit-flip fuzz sweep (must cleanly return Ok or LZW Codec error).
    let sample_in: Vec<u8> = (0..512_usize).map(|i| ((i * 29) ^ (i >> 3)) as u8).collect();
    let mut sample_enc = Vec::new();
    encode_lzw(&sample_in, &mut sample_enc, &mut tracker).unwrap();
    let mut fuzz_out = vec![0_u8; sample_in.len()];
    for trunc_len in 0..sample_enc.len() {
        let res = decode_lzw(&sample_enc[..trunc_len], &mut fuzz_out);
        match res {
            Ok(n) => assert!(n <= sample_in.len()),
            Err(e) => assert!(matches!(e, TiffError::Codec { scheme: COMPRESSION_LZW, .. })),
        }
    }
    for byte_idx in 0..sample_enc.len() {
        for bit in [0x01_u8, 0x08, 0x80] {
            let mut corrupted = sample_enc.clone();
            corrupted[byte_idx] ^= bit;
            let res = decode_lzw(&corrupted, &mut fuzz_out);
            match res {
                Ok(n) => assert!(n <= sample_in.len()),
                Err(e) => assert!(matches!(e, TiffError::Codec { scheme: COMPRESSION_LZW, .. })),
            }
        }
    }
}

struct MockLegacyIo {
    data: Vec<u8>,
    tracker: AllocTracker,
    warnings: std::cell::RefCell<Vec<String>>,
}

impl CodecIoContext for MockLegacyIo {
    fn read_raw_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        let start = offset as usize;
        let n = buf.len().min(self.data.len().saturating_sub(start));
        buf[..n].copy_from_slice(&self.data[start..start + n]);
        Ok(n)
    }

    fn strile_offset(&mut self, _index: u64) -> TiffResult<u64> {
        Ok(0)
    }

    fn strile_count(&self) -> u64 {
        1
    }

    fn strile_byte_count(&mut self, _index: u64) -> TiffResult<u64> {
        Ok(self.data.len() as u64)
    }

    fn emit_diagnostic(&self, diag: &Diagnostic) {
        self.warnings.borrow_mut().push(diag.format_message());
    }

    fn tracker(&mut self) -> &mut AllocTracker {
        &mut self.tracker
    }
}

#[test]
fn test_lzw_codec_trait_hooks_and_alloc_limits() {
    let mut codec = LzwCodec::new();
    assert_eq!(codec.scheme(), COMPRESSION_LZW);
    assert_eq!(codec.name(), "LZW");
    assert!(codec.supports_predictor());
    assert!(!codec.codec_fields().is_empty());
    assert!(!codec.last_decode_was_compat());
    assert_eq!(codec.clone_codec().scheme(), COMPRESSION_LZW);

    assert_eq!(codec.vget_field(TIFFTAG_PREDICTOR), None);
    assert_eq!(codec.vget_field(999), None);
    assert!(!codec
        .vset_field(999, CodecFieldVal::U16(1))
        .unwrap());
    assert!(codec
        .vset_field(TIFFTAG_PREDICTOR, CodecFieldVal::U16(2))
        .unwrap());
    assert_eq!(
        codec.vget_field(TIFFTAG_PREDICTOR),
        Some(CodecFieldVal::U16(2))
    );
    assert!(codec
        .vset_field(TIFFTAG_PREDICTOR, CodecFieldVal::U32(3))
        .unwrap());
    assert_eq!(
        codec.vget_field(TIFFTAG_PREDICTOR),
        Some(CodecFieldVal::U16(3))
    );
    assert!(codec
        .vset_field(TIFFTAG_PREDICTOR, CodecFieldVal::U32(u32::MAX))
        .is_err());
    assert!(codec
        .vset_field(TIFFTAG_PREDICTOR, CodecFieldVal::F64(1.0))
        .is_err());

    let mut noop = NoopCodecIoContext::new();
    let dir_ok = CodecDirSnapshot {
        compression: COMPRESSION_LZW,
        predictor: 2,
        bits_per_sample: 16,
        ..Default::default()
    };
    codec.setup_decode(&dir_ok, &mut noop).unwrap();
    codec.setup_encode(&dir_ok).unwrap();

    let dir_fp = CodecDirSnapshot {
        compression: COMPRESSION_LZW,
        predictor: 3,
        bits_per_sample: 32,
        sample_format: SAMPLEFORMAT_IEEEFP,
        ..Default::default()
    };
    codec.setup_encode(&dir_fp).unwrap();

    let dir_bad_sf = CodecDirSnapshot {
        compression: COMPRESSION_LZW,
        predictor: 3,
        bits_per_sample: 32,
        sample_format: SAMPLEFORMAT_UINT,
        ..Default::default()
    };
    assert!(codec.setup_encode(&dir_bad_sf).is_err());
    assert!(codec.setup_decode(&dir_bad_sf, &mut noop).is_err());

    let dir_bad_hor = CodecDirSnapshot {
        compression: COMPRESSION_LZW,
        predictor: 2,
        bits_per_sample: 4,
        ..Default::default()
    };
    assert!(codec.setup_encode(&dir_bad_hor).is_err());

    let dir_bad_fp = CodecDirSnapshot {
        compression: COMPRESSION_LZW,
        predictor: 3,
        bits_per_sample: 8,
        ..Default::default()
    };
    assert!(codec.setup_encode(&dir_bad_fp).is_err());

    // setup_decode with MockLegacyIo emits warning when strip 0 is legacy LSB LZW,
    // stays silent for MSB streams or short strips, and propagates invalid predictor errors.
    assert!(codec.setup_decode(&dir_bad_hor, &mut noop).is_err());
    let mut short_io = MockLegacyIo {
        data: vec![0x00],
        tracker: AllocTracker::default(),
        warnings: std::cell::RefCell::new(Vec::new()),
    };
    codec
        .setup_decode(&CodecDirSnapshot::default(), &mut short_io)
        .unwrap();
    assert!(short_io.warnings.borrow().is_empty());

    let mut msb_io = MockLegacyIo {
        data: vec![0x80, 0x01],
        tracker: AllocTracker::default(),
        warnings: std::cell::RefCell::new(Vec::new()),
    };
    codec
        .setup_decode(&CodecDirSnapshot::default(), &mut msb_io)
        .unwrap();
    assert!(msb_io.warnings.borrow().is_empty());

    let mut legacy_io = MockLegacyIo {
        data: vec![0x00, 0x83, 0x04, 0x09, 0x12, 0x10],
        tracker: AllocTracker::default(),
        warnings: std::cell::RefCell::new(Vec::new()),
    };
    codec
        .setup_decode(&CodecDirSnapshot::default(), &mut legacy_io)
        .unwrap();
    assert_eq!(legacy_io.warnings.borrow().len(), 1);

    let mut tracker = AllocTracker::default();
    let chunk = ChunkInfo {
        expected_decoded_bytes: 3,
        ..Default::default()
    };
    let mut out = [0_u8; 4];
    assert!(codec
        .decode_chunk(&[0x12, 0x34], &mut out, &chunk, &mut tracker)
        .is_err());
    assert_eq!(
        codec
            .decode_chunk(&legacy_io.data, &mut out, &chunk, &mut tracker)
            .unwrap(),
        3
    );
    assert!(codec.last_decode_was_compat());
    assert_eq!(&out[..3], &[0x41, 0x41, 0x41]);

    // Too-small output buffer for expected_decoded_bytes errors cleanly.
    let mut tiny = [0_u8; 2];
    assert!(codec
        .decode_chunk(&legacy_io.data, &mut tiny, &chunk, &mut tracker)
        .is_err());

    // Normal encode_chunk + expected_decoded_bytes == 0 decode_chunk + cleanup.
    let mut enc = Vec::new();
    codec
        .encode_chunk(b"ABCABC", &mut enc, &ChunkInfo::default(), &mut tracker)
        .unwrap();
    let mut dec6 = [0_u8; 6];
    assert_eq!(
        codec
            .decode_chunk(&enc, &mut dec6, &ChunkInfo::default(), &mut tracker)
            .unwrap(),
        6
    );
    assert!(!codec.last_decode_was_compat());
    assert_eq!(&dec6, b"ABCABC");

    // Multi-strip reuse of persistent hash_slots / decode_table + Debug/Eq/epoch wrap.
    assert!(format!("{codec:?}").contains("LzwCodec"));
    assert_eq!(codec, codec.clone());
    let mut enc2 = Vec::new();
    codec
        .encode_chunk(b"XYZXYZXYZ", &mut enc2, &ChunkInfo::default(), &mut tracker)
        .unwrap();
    let mut dec9 = [0_u8; 9];
    assert_eq!(
        codec
            .decode_chunk(&enc2, &mut dec9, &ChunkInfo::default(), &mut tracker)
            .unwrap(),
        9
    );
    assert_eq!(&dec9, b"XYZXYZXYZ");

    let mut slots = [0x1234_5678_u64; HASH_SIZE];
    let mut epoch = u32::MAX;
    advance_hash_epoch(&mut slots, &mut epoch);
    assert_eq!(epoch, 1);
    assert_eq!(slots[0], 0);

    codec.cleanup();
    assert_eq!(codec.vget_field(TIFFTAG_PREDICTOR), None);

    // AllocTracker fallback to 1-byte step when chunked growth exceeds tight single-alloc cap,
    // plus failures at initial CLEAR, mid-loop code, 4094-reset CLEAR, final code, and flush.
    let simple = [7_u8, 7, 7, 8, 8, 7, 7, 6, 6, 6]; // encodes to 11 bytes
    let mut tight11 = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(11));
    let mut tight_out = Vec::new();
    encode_lzw(&simple, &mut tight_out, &mut tight11).unwrap();
    assert_eq!(tight_out.len(), 11);

    for cap in [1_usize, 2, 8, 9, 10] {
        let mut tight = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(cap));
        let mut fail_out = Vec::new();
        assert!(matches!(
            encode_lzw(&simple, &mut fail_out, &mut tight),
            Err(TiffError::AllocationLimitExceeded { .. })
        ));
    }

    let mut cap_empty = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(1));
    let mut fail_empty = Vec::new();
    assert!(matches!(
        encode_lzw(&[], &mut fail_empty, &mut cap_empty),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // Probe a large dictionary-reset stream across the ~5403-byte 4094-entry reset boundary so
    // `write_code(CODE_CLEAR, ...)` at reset time also exercises the allocation-error branch.
    let reset_input: Vec<u8> = (0..12_000_usize)
        .map(|i| ((i.wrapping_mul(37)) ^ (i >> 3)) as u8)
        .collect();
    let mut reset_full = Vec::new();
    encode_lzw(&reset_input, &mut reset_full, &mut tracker).unwrap();
    let mut hit_reset_cap_err = false;
    for cap in 5395_usize..=5415 {
        let mut t = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(cap));
        let mut tmp = Vec::new();
        if encode_lzw(&reset_input, &mut tmp, &mut t).is_err() {
            hit_reset_cap_err = true;
        }
    }
    assert!(hit_reset_cap_err);
}

#[test]
fn test_lzw_partial_output_clamps_fp_bps_error_and_oom_paths() {
    let mut tracker = AllocTracker::default();
    // 1. Partial output buffer clamping on normal multi-byte dictionary symbol (`rem < len`, line 310)
    // and on `KwKwK` (`rem <= prev_len` and `prev_len < rem < total_len`, lines 329-333).
    // Input "ABCAB" -> dict[258]="AB"; input "ABABC": A, B, 258("AB"), C; wait "ABAB" hits KwKwK (`prev="AB"` len 2, code=259 -> "ABA" len 3):
    let mut kwkwk_enc = Vec::new();
    encode_lzw(b"XABABA", &mut kwkwk_enc, &mut tracker).unwrap();
    // Dict emits: X (len 1), A (1), B (1), 259="AB" (2) when enc is "XABABA"? Wait let's force exact lengths:
    let mut seq_enc = Vec::new();
    encode_lzw(b"ABABAB", &mut seq_enc, &mut tracker).unwrap();
    // Decodes: "A" (1), "B" (2), "AB" (4), "AB" (6) -> actually "ABABA": A, B, AB(258), KwKwK? Wait:
    // A -> B (258="AB"), read A, B -> emit 258("AB"), add 259="BA"; read A -> KwKwK? For KwKwK: "ABAB":
    // A(out=1, prev=A), B(out=2, prev=B, t[258]=AB), A(prev=A, B?): "AAA" emits A, KwKwK=AA!
    // "AAAA": A (258=AA), read AA(258), next=259(AAA)! So "AAAAAA": A(1), AA(3), AAA(6)!
    let mut rep_enc = Vec::new();
    encode_lzw(b"AAAAAAAAA", &mut rep_enc, &mut tracker).unwrap();
    // Decodes: A(pos 1), AA(258, pos 3), AAA(259=KwKwK! pos 6), AAA(259 normal! pos 9).
    for exact_len in 1_usize..=8 {
        let mut partial = vec![0_u8; exact_len];
        let n = decode_lzw(&rep_enc, &mut partial).unwrap();
        assert_eq!(n, exact_len);
        assert!(partial.iter().all(|&b| b == b'A'));
    }
    // KwKwK specifically clamped inside `prev_len < rem < total_len` (`ABAB`? Wait: `A B AB` puts `258="AB"`, then `C`? No,
    // `AB` adds 258="AB", next read `258` ("AB"), next read `259` ("ABA" KwKwK) -> "ABABABA"!):
    let mut kw_stream = Vec::new();
    encode_lzw(b"ABABABA", &mut kw_stream, &mut tracker).unwrap();
    for exact_len in 1_usize..=7 {
        let mut partial = vec![0_u8; exact_len];
        let n = decode_lzw(&kw_stream, &mut partial).unwrap();
        assert_eq!(n, exact_len);
        assert_eq!(&partial, &b"ABABABA"[..exact_len]);
    }

    // 2. Predictor validation: FloatingPoint predictor rejects non-16/24/32/64 bit samples cleanly.
    let mut codec = LzwCodec::default();
    let mut noop = NoopCodecIoContext::new();
    let bad_dir = CodecDirSnapshot {
        compression: COMPRESSION_LZW,
        predictor: 3,
        bits_per_sample: 8,
        sample_format: SAMPLEFORMAT_IEEEFP,
        samples_per_pixel: 1,
        ..Default::default()
    };
    assert!(matches!(
        codec.setup_decode(&bad_dir, &mut noop),
        Err(TiffError::Unsupported(_))
    ));

    // 3. Tight AllocTracker on empty + short + CLEAR-boundary `encode_lzw` covers all `write_code` OOM `?` paths.
    for cap in [1_usize, 2] {
        let mut t = AllocTracker::new(&OpenOptions::new().with_max_cumulated_mem_alloc(cap));
        let mut out = Vec::new();
        assert!(encode_lzw(&[], &mut out, &mut t).is_err());
        t.record_free(out.capacity());
    }
    let mut seen_oom = false;
    for cap in 1_usize..=16 {
        let mut t = AllocTracker::new(&OpenOptions::new().with_max_cumulated_mem_alloc(cap));
        let mut out = Vec::new();
        if encode_lzw(b"ABC", &mut out, &mut t).is_err() {
            seen_oom = true;
        }
        t.record_free(out.capacity());
    }
    assert!(seen_oom);

    // Hit OOM right at the free_ent == 4094 tail CLEAR + EOI emission (lines 582, 586, 591).
    let mut boundary_4093 = Vec::new();
    let mut v = 0_u16;
    'outer: for i in 0_u16..256 {
        for j in 0_u16..256 {
            if boundary_4093.len() >= 7700 {
                break 'outer;
            }
            boundary_4093.push(((i + j) & 0xff) as u8);
            boundary_4093.push(((i * 3 + j * 5 + v) & 0xff) as u8);
            v = v.wrapping_add(1);
        }
    }
    let mut full = Vec::new();
    let mut t_ok = AllocTracker::default();
    encode_lzw(&boundary_4093, &mut full, &mut t_ok).unwrap();
    for cap in (full.len().saturating_sub(16))..=full.len() + 8 {
        let mut t = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(cap));
        let mut out = Vec::new();
        match encode_lzw(&boundary_4093, &mut out, &mut t) {
            Ok(()) => {}
            Err(e) => assert!(matches!(e, TiffError::AllocationLimitExceeded { .. })),
        }
        t.record_free(out.capacity());
        assert_eq!(t.current_cumulated(), 0);
    }
}
