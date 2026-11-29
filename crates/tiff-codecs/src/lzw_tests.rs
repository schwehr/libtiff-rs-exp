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

    // Direct emit_chain safety checks against crafted corrupted table invariants.
    let mut bad_table = build_base_table();
    let mut scratch = [0_u8; 4];
    assert!(emit_chain(&bad_table, 4096, 1, &mut scratch).is_err());
    assert!(emit_chain(&bad_table, 300, 1, &mut scratch).is_err());
    bad_table[300] = LzwEntry {
        prefix: 300,
        first_byte: 1,
        last_byte: 1,
        len: 2,
    };
    assert!(emit_chain(&bad_table, 300, 2, &mut scratch).is_err());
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
        ..Default::default()
    };
    codec.setup_encode(&dir_fp).unwrap();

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
