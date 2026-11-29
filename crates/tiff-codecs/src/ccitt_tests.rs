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
use std::process::Command;
use tiff_core::alloc::OpenOptions;
use tiff_core::tags::FAXMODE_CLASSIC;

fn push_bits(buf: &mut Vec<u8>, acc: &mut u8, bits_used: &mut u8, bits: u16, len: u8) {
    for shift in (0..len).rev() {
        *acc = (*acc << 1) | (((bits >> shift) & 1) as u8);
        *bits_used += 1;
        if *bits_used == 8 {
            buf.push(*acc);
            *acc = 0;
            *bits_used = 0;
        }
    }
}

#[test]
fn test_t4_huffman_tables_kraft_inequality() {
    let check_table = |term: &[HuffCode; 64], makeup: &[HuffCode; 27], name: &str| {
        let mut kraft = 0_u64; // scaled by 2^13 = 8192
        let mut seen = Vec::with_capacity(term.len() + makeup.len() + EXT_MAKEUP.len() + 1);
        for c in term.iter().chain(makeup.iter()).chain(EXT_MAKEUP.iter()) {
            assert!(c.len >= 2 && c.len <= 13);
            kraft += 1_u64 << (13 - c.len);
            seen.push((c.bits, c.len));
        }
        // EOL (000000000001, 12 bits -> weight 2). In ITU-T T.4, the 8-leading-zero subtree
        // `00000000*` (32 leaves out of 8192) is reserved for EOL synchronization except EOL
        // itself, so terminals + makeups + ext_makeups + EOL sum to 8192 - 32 + 2 = 8162.
        seen.push((0x01, 12));
        kraft += 1_u64 << (13 - 12);
        assert_eq!(kraft, 8162, "{name} Huffman table violated T.4 Kraft equality");

        // Also assert strict prefix-freeness: no code is a prefix of any other.
        for (i, &(b1, l1)) in seen.iter().enumerate() {
            for &(b2, l2) in &seen[i + 1..] {
                let is_prefix = if l1 <= l2 {
                    (b2 >> (l2 - l1)) == b1
                } else {
                    (b1 >> (l1 - l2)) == b2
                };
                assert!(!is_prefix, "{name} Huffman table has prefix collision");
            }
        }
    };
    check_table(&WHITE_TERM, &WHITE_MAKEUP, "White");
    check_table(&BLACK_TERM, &BLACK_MAKEUP, "Black");
}

#[test]
fn test_libtiff_bitstream_parity_all_modes() {
    let mut tracker = AllocTracker::default();
    let img = [0xff_u8, 0x00, 0x00, 0xff];

    // CCITTRLE MSB MINISWHITE & MINISBLACK
    for photo in [PHOTOMETRIC_MINISWHITE, PHOTOMETRIC_MINISBLACK] {
        let cfg = CcittConfig::new(COMPRESSION_CCITTRLE).with_photometric(photo);
        let mut out = Vec::new();
        encode_ccitt(&img, &mut out, 16, 2, &cfg, &mut tracker).unwrap();
        assert_eq!(out, [0x35, 0x16, 0x60, 0x98, 0xa0]);
    }

    // CCITTRLE LSB2MSB
    let cfg_lsb = CcittConfig::new(COMPRESSION_CCITTRLE).with_fill_order(FILLORDER_LSB2MSB);
    let mut out_lsb = Vec::new();
    encode_ccitt(&img, &mut out_lsb, 16, 2, &cfg_lsb, &mut tracker).unwrap();
    assert_eq!(out_lsb, [0xac, 0x68, 0x06, 0x19, 0x05]);

    // CCITTRLEW word-aligned rows
    let cfg_rlew = CcittConfig::new(COMPRESSION_CCITTRLEW);
    let mut out_rlew = Vec::new();
    encode_ccitt(&img, &mut out_rlew, 16, 2, &cfg_rlew, &mut tracker).unwrap();
    assert_eq!(out_rlew, [0x35, 0x16, 0x60, 0x00, 0x98, 0xa0]);

    // G3 1D default (CLASSF = NORTC), FILLBITS, and CLASSIC (with 6-EOL RTC)
    let cfg_g3 = CcittConfig::new(COMPRESSION_CCITTFAX3);
    let mut out_g3 = Vec::new();
    encode_ccitt(&img, &mut out_g3, 16, 2, &cfg_g3, &mut tracker).unwrap();
    assert_eq!(out_g3, [0x00, 0x13, 0x51, 0x66, 0x00, 0x33, 0x14]);

    let cfg_g3_fill = cfg_g3.clone().with_group3_options(GROUP3OPT_FILLBITS);
    let mut out_fill = Vec::new();
    encode_ccitt(&img, &mut out_fill, 16, 2, &cfg_g3_fill, &mut tracker).unwrap();
    assert_eq!(out_fill, [0x00, 0x01, 0x35, 0x16, 0x60, 0x01, 0x98, 0xa0]);

    let cfg_g3_noeol_rtc = cfg_g3.clone().with_fax_mode(FAXMODE_NOEOL);
    let mut out_rtc = Vec::new();
    encode_ccitt(&img, &mut out_rtc, 16, 2, &cfg_g3_noeol_rtc, &mut tracker).unwrap();
    assert_eq!(
        out_rtc,
        [0x35, 0x16, 0x73, 0x14, 0x00, 0x10, 0x01, 0x00, 0x10, 0x01, 0x00, 0x10, 0x01, 0x00]
    );

    // G3 2D default & FILLBITS
    let cfg_g3_2d = cfg_g3.clone().with_group3_options(GROUP3OPT_2DENCODING);
    let mut out_2d = Vec::new();
    encode_ccitt(&img, &mut out_2d, 16, 2, &cfg_g3_2d, &mut tracker).unwrap();
    assert_eq!(out_2d, [0x00, 0x19, 0xa8, 0xb3, 0x00, 0x11, 0x98, 0xa0]);

    let cfg_g3_2d_fill = cfg_g3
        .clone()
        .with_group3_options(GROUP3OPT_2DENCODING | GROUP3OPT_FILLBITS);
    let mut out_2d_fill = Vec::new();
    encode_ccitt(&img, &mut out_2d_fill, 16, 2, &cfg_g3_2d_fill, &mut tracker).unwrap();
    assert_eq!(out_2d_fill, [0x00, 0x01, 0x9a, 0x8b, 0x30, 0x01, 0x19, 0x8a]);

    let cfg_g3_2d_classic = cfg_g3_2d.clone().with_fax_mode(FAXMODE_CLASSIC);
    let mut out_2d_classic = Vec::new();
    encode_ccitt(&img, &mut out_2d_classic, 16, 2, &cfg_g3_2d_classic, &mut tracker).unwrap();
    assert_eq!(
        out_2d_classic,
        [
            0x00, 0x19, 0xa8, 0xb3, 0x00, 0x11, 0x98, 0xa0, // rows
            0x00, 0x18, 0x00, 0xc0, 0x06, 0x00, 0x30, 0x01, 0x80, 0x0c, // 2D RTC
        ]
    );

    // G4 MSB & LSB & w=9 non-byte-aligned
    let cfg_g4 = CcittConfig::new(COMPRESSION_CCITTFAX4);
    let mut out_g4 = Vec::new();
    encode_ccitt(&img, &mut out_g4, 16, 2, &cfg_g4, &mut tracker).unwrap();
    assert_eq!(out_g4, [0x26, 0xa2, 0xcc, 0xc5, 0x00, 0x10, 0x01]);

    let cfg_g4_lsb = cfg_g4.clone().with_fill_order(FILLORDER_LSB2MSB);
    let mut out_g4_lsb = Vec::new();
    encode_ccitt(&img, &mut out_g4_lsb, 16, 2, &cfg_g4_lsb, &mut tracker).unwrap();
    assert_eq!(out_g4_lsb, [0x64, 0x45, 0x33, 0xa3, 0x00, 0x08, 0x80]);

    let img9 = [0xff_u8, 0x80, 0x00, 0x00];
    let mut out_g4_9 = Vec::new();
    encode_ccitt(&img9, &mut out_g4_9, 9, 2, &cfg_g4, &mut tracker).unwrap();
    assert_eq!(out_g4_9, [0x26, 0xa2, 0x1a, 0x06, 0xe0, 0x02, 0x00, 0x20]);
}

#[test]
fn test_ccitt_roundtrips_all_widths_and_2d_modes() {
    let mut tracker = AllocTracker::default();
    // Large width (3000 px) exercises >2560 extended makeup + standard makeup + all 2D modes:
    // Pass, Horizontal, Vertical(-3..+3), byte/non-byte boundaries, and multi-byte aligned fills.
    let widths = [1_u32, 7, 8, 9, 16, 63, 64, 128, 1728, 2048, 3000];
    for &w in &widths {
        let rb = (w as usize).div_ceil(8);
        let rows = 8_u32;
        let mut src = vec![0_u8; rb * (rows as usize)];
        for r in 0..(rows as usize) {
            for x in 0..(w as usize) {
                let bit = match r {
                    0 => false, // all white (tests long white makeup > 2560!)
                    1 => true,  // all black (tests long black makeup > 2560!)
                    2 => ((x + 1) % 7) < 3,
                    3 => ((x + 3) % 7) < 3, // shifts by -2 (VL2)
                    4 => ((x + 6) % 7) < 3, // shifts by -3 (VL3)
                    5 => ((x + 3) % 7) < 3, // shifts by +3 (VR3)
                    6 => ((x + 1) % 7) < 3, // shifts by +2 (VR2) and pass modes
                    _ => (x ^ (x >> 2)) & 1 != 0,
                };
                if bit {
                    src[r * rb + (x >> 3)] |= 1 << (7 - (x & 7));
                }
            }
        }
        // Expected masked input (trailing bits past `w` are zeroed on decode).
        let mut expected = src.clone();
        if (w & 7) != 0 {
            let tail_mask = 0xff_u8 << (8 - (w & 7));
            for r in 0..(rows as usize) {
                expected[r * rb + rb - 1] &= tail_mask;
            }
        }

        let configs = [
            CcittConfig::new(COMPRESSION_CCITTRLE),
            CcittConfig::new(COMPRESSION_CCITTRLEW),
            CcittConfig::new(COMPRESSION_CCITTFAX3),
            CcittConfig::new(COMPRESSION_CCITTFAX3).with_group3_options(GROUP3OPT_FILLBITS),
            CcittConfig::new(COMPRESSION_CCITTFAX3).with_group3_options(GROUP3OPT_2DENCODING),
            CcittConfig::new(COMPRESSION_CCITTFAX3)
                .with_group3_options(GROUP3OPT_2DENCODING | GROUP3OPT_FILLBITS)
                .with_g3_2d_k(4),
            CcittConfig::new(COMPRESSION_CCITTFAX3)
                .with_fax_mode(FAXMODE_NOEOL | FAXMODE_BYTEALIGN),
            CcittConfig::new(COMPRESSION_CCITTFAX3)
                .with_fax_mode(FAXMODE_NOEOL | FAXMODE_WORDALIGN)
                .with_fill_order(FILLORDER_LSB2MSB),
            CcittConfig::new(COMPRESSION_CCITTFAX4),
            CcittConfig::new(COMPRESSION_CCITTFAX4).with_fill_order(FILLORDER_LSB2MSB),
        ];

        for cfg in configs {
            let mut enc = Vec::new();
            encode_ccitt(&src, &mut enc, w, rows, &cfg, &mut tracker).unwrap();
            let mut dcfg = cfg.clone();
            let mut dec = vec![0xaa_u8; expected.len()];
            let n = decode_ccitt(&enc, &mut dec, w, rows, &mut dcfg).unwrap();
            assert_eq!(n, expected.len());
            assert_eq!(dec, expected, "mismatch w={w} cfg={cfg:?}");
            assert_eq!(dcfg.bad_fax_lines, 0);
            assert_eq!(dcfg.clean_fax_data, CLEANFAXDATA_CLEAN);
            assert_eq!(dcfg.consecutive_bad_fax_lines, 0);
        }
    }
}

#[test]
fn test_ccitt_2d_uncompressed_extension() {
    // Construct a G4 row of 20 pixels using Uncompressed escape (`0000001111`):
    // escape(10: 0x0f), `1` (1 black), `01` (W1 B1), `001` (W2 B1), `0001` (W3 B1), `00001` (W4 B1),
    // `000001` (5 whites) -> 1 + 2 + 3 + 4 + 5 + 5 = 20? Wait:
    // 1 (1px: 1), 01 (2px: 01), 001 (3px: 001), 0001 (4px: 0001), 00001 (5px: 00001) = 15 px,
    // `000001` (5 whites: 00000) = 20 px! Exit `00000010` (T=0) + V(0) `1`? Actually x==width ends row.
    let mut bits = Vec::new();
    let (mut acc, mut used) = (0_u8, 0_u8);
    push_bits(&mut bits, &mut acc, &mut used, 0x0f, 10); // escape
    push_bits(&mut bits, &mut acc, &mut used, 0x01, 1); // 1
    push_bits(&mut bits, &mut acc, &mut used, 0x01, 2); // 01
    push_bits(&mut bits, &mut acc, &mut used, 0x01, 3); // 001
    push_bits(&mut bits, &mut acc, &mut used, 0x01, 4); // 0001
    push_bits(&mut bits, &mut acc, &mut used, 0x01, 5); // 00001
    push_bits(&mut bits, &mut acc, &mut used, 0x01, 6); // 00000
    if used > 0 {
        bits.push(acc << (8 - used));
    }

    // Rejected/recovered when GROUP4OPT_UNCOMPRESSED not set:
    let mut cfg_no = CcittConfig::new(COMPRESSION_CCITTFAX4);
    let mut out_no = [0_u8; 3];
    decode_ccitt(&bits, &mut out_no, 20, 1, &mut cfg_no).unwrap();
    assert_eq!(cfg_no.bad_fax_lines, 1);

    // Decoded accurately when GROUP4OPT_UNCOMPRESSED is set:
    let mut cfg_yes = CcittConfig::new(COMPRESSION_CCITTFAX4)
        .with_group4_options(GROUP4OPT_UNCOMPRESSED);
    let mut out_yes = [0_u8; 3];
    decode_ccitt(&bits, &mut out_yes, 20, 1, &mut cfg_yes).unwrap();
    assert_eq!(cfg_yes.bad_fax_lines, 0);
    // Expected pixels: 1 01 001 0001 00001 00000 = 1010_0100 0100_0010 0000_0000 = a4 42 00
    assert_eq!(out_yes, [0xa4, 0x42, 0x00]);

    // Test uncompressed exit (`00000001` + T=0/1) mid-row then V(0) to EOL on 16-pixel row:
    // escape(10) + `1`(1: black px0) + `00000001`(8: 1 white px1 + exit) + `T=1`(1: next black) + B14 (`00000000` invalid? use H(0,14) or V(0) if ref has change!)
    // Simpler: row0 all black (`0xff, 0xff`), row1: escape(10) + `1`(1: black px0) + `00000001`(8: 1 white px1 + exit) + `T=0`(1: next white) + V(0) (`1` -> width=16)!
    let mut b2 = Vec::new();
    let (mut a2, mut u2) = (0_u8, 0_u8);
    // Row 0: H(0, 16) = 001 + W0(00110101) + B16(0000010111)
    push_bits(&mut b2, &mut a2, &mut u2, 0x01, 3);
    push_bits(&mut b2, &mut a2, &mut u2, 0x35, 8);
    push_bits(&mut b2, &mut a2, &mut u2, 0x17, 10);
    // Row 1: escape(10) + `1`(1: black at 0) + `00000001` (1 white at 1 + exit) + T=0 (next white) + V(0) (`1` -> end of line 16)
    push_bits(&mut b2, &mut a2, &mut u2, 0x0f, 10);
    push_bits(&mut b2, &mut a2, &mut u2, 0x01, 1);
    push_bits(&mut b2, &mut a2, &mut u2, 0x01, 8);
    push_bits(&mut b2, &mut a2, &mut u2, 0x00, 1);
    push_bits(&mut b2, &mut a2, &mut u2, 0x01, 1);
    if u2 > 0 {
        b2.push(a2 << (8 - u2));
    }
    let mut cfg2 = CcittConfig::new(COMPRESSION_CCITTFAX4)
        .with_group4_options(GROUP4OPT_UNCOMPRESSED);
    let mut out2 = [0_u8; 4];
    decode_ccitt(&b2, &mut out2, 16, 2, &mut cfg2).unwrap();
    assert_eq!(cfg2.bad_fax_lines, 0);
    assert_eq!(out2, [0xff, 0xff, 0x80, 0x00]);
}

#[test]
fn test_ccitt_bad_fax_line_recovery_and_edge_errors() {
    // 1. G3 1D 3 rows with middle row corrupted (EOLs preserved: 00 01 a8 | 00 01 7f 05 c0 | 01 a8).
    let g3_bad_mid = [0x00_u8, 0x01, 0xa8, 0x00, 0x01, 0x7f, 0x05, 0xc0, 0x01, 0xa8];
    let mut cfg = CcittConfig::new(COMPRESSION_CCITTFAX3).with_group3_options(GROUP3OPT_FILLBITS);
    let mut out = [0xff_u8; 6];
    decode_ccitt(&g3_bad_mid, &mut out, 16, 3, &mut cfg).unwrap();
    assert_eq!(out, [0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    assert_eq!(cfg.bad_fax_lines, 1);
    assert_eq!(cfg.consecutive_bad_fax_lines, 1);
    assert_eq!(cfg.clean_fax_data, CLEANFAXDATA_REGENERATED);

    // 2. G3 missing initial EOL + premature EOF on trailing lines -> consecutive bad lines >= 2
    let g3_garb = [0xff_u8, 0x00, 0x10];
    let mut out3 = [0xaa_u8; 6];
    decode_ccitt(&g3_garb, &mut out3, 16, 3, &mut cfg).unwrap();
    assert_eq!(cfg.bad_fax_lines, 3);
    assert_eq!(cfg.consecutive_bad_fax_lines, 3);
    assert_eq!(cfg.clean_fax_data, CLEANFAXDATA_REGENERATED);

    // 3. NOEOL corrupted / premature EOF -> CLEANFAXDATA_UNCLEAN without panic
    let mut cfg_noeol = CcittConfig::new(COMPRESSION_CCITTRLE);
    let mut out_rle = [0xaa_u8; 4];
    decode_ccitt(&[0x00, 0x00], &mut out_rle, 16, 2, &mut cfg_noeol).unwrap();
    assert_eq!(cfg_noeol.bad_fax_lines, 2);
    assert_eq!(cfg_noeol.clean_fax_data, CLEANFAXDATA_UNCLEAN);

    // 4. G3-2D truncated tag bit, premature EOL mid-1D run, & G4 invalid 2D modes
    let mut cfg_2d = CcittConfig::new(COMPRESSION_CCITTFAX3).with_group3_options(GROUP3OPT_2DENCODING);
    let mut out_2d = [0_u8; 4];
    decode_ccitt(&[0x00, 0x10], &mut out_2d, 16, 2, &mut cfg_2d).unwrap();
    assert!(cfg_2d.bad_fax_lines >= 1);
    let mut cfg_eol1d = CcittConfig::new(COMPRESSION_CCITTFAX3);
    decode_ccitt(&[0x00, 0x10, 0x00, 0x10], &mut out_2d[..2], 16, 1, &mut cfg_eol1d).unwrap();
    assert_eq!(cfg_eol1d.bad_fax_lines, 1);

    let mut cfg_g4 = CcittConfig::new(COMPRESSION_CCITTFAX4).with_group4_options(GROUP4OPT_UNCOMPRESSED);
    let mut out_g4 = [0_u8; 2];
    for bad_stream in [
        &[0x00, 0x10][..],       // Premature EOL in 2D
        &[0x02, 0x00][..],       // Invalid uncompressed escape (`00000010...`)
        &[0x00, 0x80][..],       // Invalid 7-zero 2D sequence
        &[0x03, 0xc0, 0x04][..], // zeros == 11 + 1 inside uncompressed segment -> PrematureEol
        &[0x03, 0xc0, 0x00, 0x40][..], // >11 zeros inside uncompressed segment -> PrematureEol
        &[0x03, 0xc0, 0x00][..], // Truncated inside uncompressed segment
        &[0x03, 0xd5, 0x01][..], // Truncated exit `T` bit after uncompressed zeros=7 + `1`
        &[0x03, 0xc2, 0x00][..], // Uncompressed exit immediately at x == 0 (`a0 = -1`) then invalid
        &[0x20][..],             // Horizontal mode truncated
        &[0x60][..],             // Vert(+1) past width=16 when b1 == 16 (`target > width`)
        // Truncated 2D prefixes starting directly at bit 0:
        &[0x00][..],
        &[0x02][..],
        &[0x04][..],
        &[0x08][..],
        &[0x40][..],
    ] {
        decode_ccitt(bad_stream, &mut out_g4, 16, 1, &mut cfg_g4).unwrap();
        assert_eq!(cfg_g4.bad_fax_lines, 1, "expected bad line for {bad_stream:02x?}");
    }

    // Pass mode finishing row when ref_row is all white (b1 == width -> b2 = width): `clean_fax_data == CLEAN`!
    decode_ccitt(&[0x10], &mut out_g4, 16, 1, &mut cfg_g4).unwrap();
    assert_eq!(cfg_g4.bad_fax_lines, 0);
    assert_eq!(out_g4, [0x00, 0x00]);

    // Exhaustive EOF bit-truncations inside `decode_2d_mode` after a valid H(W, B) segment (`x < 32`):
    // Total bits pushed = 3 (`001`) + w.len + b.len + tail_len, chosen to be a multiple of 8.
    let cases_2d_eof: [(usize, usize, u16, u8); 13] = [
        // 3 + 6 + 7 + 0 = 16 (tail ``, 0 bits -> EOF at line 594)
        (1, 10, 0x00, 0),
        // 3 + 8 + 4 + 1 = 16 (tail `0`, 1 bit -> EOF at line 598)
        (0, 5, 0x00, 1),
        // 3 + 8 + 3 + 2 = 16 (tail `01`, 2 bits -> EOF at line 602)
        (0, 1, 0x01, 2),
        // 3 + 8 + 3 + 2 = 16 (tail `00`, 2 bits -> EOF at line 608)
        (0, 1, 0x00, 2),
        // 3 + 8 + 2 + 3 = 16 (tail `000`, 3 bits -> EOF at line 610 check / 607)
        (0, 2, 0x00, 3),
        // 3 + 6 + 3 + 4 = 16 (tail `0000`, 4 bits -> EOF at line 610)
        (1, 1, 0x00, 4),
        // 3 + 6 + 2 + 5 = 16 (tail `00001`, 5 bits -> EOF at line 615)
        (1, 2, 0x01, 5),
        // 3 + 5 + 2 + 6 = 16 (tail `000001`, 6 bits -> EOF at line 622)
        (8, 2, 0x01, 6),
        // 3 + 5 + 2 + 6 = 16 (tail `000000`, 6 bits -> EOF at line 625)
        (8, 2, 0x00, 6),
        // 3 + 4 + 2 + 7 = 16 (tail `0000001`, 7 bits -> EOF at line 631)
        (2, 2, 0x01, 7),
        // 3 + 4 + 9 + 8 = 24 (tail `00000011`, 8 bits -> EOF at line 632)
        (2, 15, 0x03, 8),
        // 3 + 6 + 6 + 9 = 24 (tail `000000111`, 9 bits -> EOF at line 633)
        (1, 8, 0x07, 9),
        // 3 + 4 + 2 + 7 = 16 (tail `0000000`, 7 bits -> EOF at line 643)
        (2, 2, 0x00, 7),
    ];
    for (w_run, b_run, tail, tail_len) in cases_2d_eof {
        let mut buf = Vec::new();
        let (mut acc, mut used) = (0_u8, 0_u8);
        push_bits(&mut buf, &mut acc, &mut used, 0x01, 3);
        let wc = WHITE_TERM[w_run];
        push_bits(&mut buf, &mut acc, &mut used, wc.bits, wc.len);
        let bc = BLACK_TERM[b_run];
        push_bits(&mut buf, &mut acc, &mut used, bc.bits, bc.len);
        if tail_len > 0 {
            push_bits(&mut buf, &mut acc, &mut used, tail, tail_len);
        }
        assert_eq!(used, 0);
        let mut o32 = [0_u8; 4];
        decode_ccitt(&buf, &mut o32, 32, 1, &mut cfg_g4).unwrap();
        assert_eq!(cfg_g4.bad_fax_lines, 1);
    }

    // Uncompressed segment terminating row exact on width=2 via 2 white pixels (`001` -> skips `*x < width` black pixel).
    let mut out_u2 = [0_u8; 1];
    decode_ccitt(&[0x03, 0xc8], &mut out_u2, 2, 1, &mut cfg_g4).unwrap();
    assert_eq!(cfg_g4.bad_fax_lines, 0);
    assert_eq!(out_u2, [0x00]);

    // Tight AllocTracker during encode_ccitt exercises `?` propagation in BitWriter/encode_2d/encode_run/RTC/EOFB.
    let big_w = 128_u32;
    let big_rb = (big_w as usize).div_ceil(8);
    let mut big_in = vec![0_u8; big_rb * 4];
    for x in 0..(big_w as usize) {
        let idx = x >> 3;
        let bit = 1 << (7 - (x & 7));
        if (x % 9) < 4 {
            big_in[big_rb + idx] |= bit;
        }
        if ((x + 2) % 9) < 4 {
            big_in[2 * big_rb + idx] |= bit;
        }
        if ((x + 5) % 13) < 2 {
            big_in[3 * big_rb + idx] |= bit;
        }
    }
    for cfg_oom in [
        CcittConfig::new(COMPRESSION_CCITTFAX3)
            .with_group3_options(GROUP3OPT_FILLBITS)
            .with_fax_mode(FAXMODE_CLASSIC),
        CcittConfig::new(COMPRESSION_CCITTFAX3)
            .with_group3_options(GROUP3OPT_2DENCODING | GROUP3OPT_FILLBITS)
            .with_fax_mode(FAXMODE_CLASSIC),
        CcittConfig::new(COMPRESSION_CCITTFAX4),
        CcittConfig::new(COMPRESSION_CCITTRLEW),
    ] {
        // Probe exact output sizes across capacities [0..=64] (using reserve steps) to fail at every `?`.
        for cap in [0_usize, 4, 8, 12, 16, 20, 24, 28, 32, 48, 64] {
            let opts = OpenOptions::new().with_max_cumulated_mem_alloc(cap);
            let mut tight = AllocTracker::new(&opts);
            let mut o = Vec::with_capacity(cap.min(16));
            let _ = encode_ccitt(&big_in, &mut o, big_w, 4, &cfg_oom, &mut tight);
        }
    }

    // G4 `V(-3)` underflow (`target < x`) when `x > 0`: `V(0)`? No, row 0 = `0x40` (`0100_0000`, `b1 = 1`!), row 1 = `VL(-3)`: `0x04` -> `1 - 3 = -2 < 0`!
    let g4_underflow = [0x26, 0xa2, 0x04]; // row0 H(0,1)... wait: `0000010` (`VL(-3)`) on row 0 where `b1=8`: wait `b1=8` -> `5`. On row 1 where `b1=1`:
    let mut cfg_u = CcittConfig::new(COMPRESSION_CCITTFAX4);
    let mut out_u = [0_u8; 2];
    decode_ccitt(&g4_underflow, &mut out_u, 8, 2, &mut cfg_u).unwrap();
    assert!(cfg_u.bad_fax_lines >= 1);

    // G4 H mode black-run error after valid white-run
    decode_ccitt(&[0x20 | (0x07 << 1), 0x00], &mut out_u, 8, 1, &mut cfg_u).unwrap();
    assert_eq!(cfg_u.bad_fax_lines, 1);

    // G4 Pass mode error when ref_row has b2 (after `VL`?) - actually `b2 < x` can only trigger if `b1` was found at `< x` (impossible since `b1 >= a0 + 1 >= x`). Wait: what about truncated uncompressed exit `T` bit (`0000001111` + `0000001` EOF)?
    let mut cfg_ueof = CcittConfig::new(COMPRESSION_CCITTFAX4)
        .with_group4_options(GROUP4OPT_UNCOMPRESSED);
    let mut out_ueof = [0_u8; 2];
    decode_ccitt(&[0x03, 0xc0, 0x40], &mut out_ueof, 16, 1, &mut cfg_ueof).unwrap();
    assert_eq!(cfg_ueof.bad_fax_lines, 1);
}

#[test]
fn test_ccitt_vset_vget_validation_and_tiffcp_differential() {
    let mut cfg = CcittConfig::new(COMPRESSION_CCITTFAX3).with_g3_2d_k(0);
    assert_eq!(cfg.g3_2d_k, 1);
    assert_eq!(cfg.vget_field(999), None);
    assert!(!cfg.vset_field(999, &CodecFieldVal::U32(0)).unwrap());

    assert!(cfg.vset_field(TIFFTAG_GROUP3OPTIONS, &CodecFieldVal::U32(5)).unwrap());
    assert_eq!(cfg.vget_field(TIFFTAG_GROUP3OPTIONS), Some(CodecFieldVal::U32(5)));
    assert!(cfg.vset_field(TIFFTAG_GROUP4OPTIONS, &CodecFieldVal::U32(2)).unwrap());
    assert_eq!(cfg.vget_field(TIFFTAG_GROUP4OPTIONS), Some(CodecFieldVal::U32(2)));
    assert!(cfg.vset_field(TIFFTAG_FAXMODE, &CodecFieldVal::I32(2)).unwrap());
    assert_eq!(cfg.vget_field(TIFFTAG_FAXMODE), Some(CodecFieldVal::I32(2)));
    assert!(cfg.vset_field(TIFFTAG_BADFAXLINES, &CodecFieldVal::U32(3)).unwrap());
    assert_eq!(cfg.vget_field(TIFFTAG_BADFAXLINES), Some(CodecFieldVal::U32(3)));
    assert!(cfg.vset_field(TIFFTAG_CLEANFAXDATA, &CodecFieldVal::U16(1)).unwrap());
    assert_eq!(cfg.vget_field(TIFFTAG_CLEANFAXDATA), Some(CodecFieldVal::U16(1)));
    assert!(cfg
        .vset_field(TIFFTAG_CONSECUTIVEBADFAXLINES, &CodecFieldVal::U32(2))
        .unwrap());
    assert_eq!(
        cfg.vget_field(TIFFTAG_CONSECUTIVEBADFAXLINES),
        Some(CodecFieldVal::U32(2))
    );

    // Bad field types
    for (tag, val) in [
        (TIFFTAG_GROUP3OPTIONS, CodecFieldVal::U16(1)),
        (TIFFTAG_GROUP4OPTIONS, CodecFieldVal::U16(1)),
        (TIFFTAG_FAXMODE, CodecFieldVal::U16(1)),
        (TIFFTAG_BADFAXLINES, CodecFieldVal::U16(1)),
        (TIFFTAG_CLEANFAXDATA, CodecFieldVal::U32(1)),
        (TIFFTAG_CONSECUTIVEBADFAXLINES, CodecFieldVal::U16(1)),
    ] {
        assert!(cfg.vset_field(tag, &val).is_err());
    }

    // Invalid configs / bounds / 0 rows
    let mut tracker = AllocTracker::default();
    let mut enc = Vec::new();
    let mut dec = [0_u8; 8];
    assert_eq!(decode_ccitt(&[], &mut dec, 8, 0, &mut cfg).unwrap(), 0);
    encode_ccitt(&[], &mut enc, 8, 0, &cfg, &mut tracker).unwrap();

    assert!(encode_ccitt(&[0; 4], &mut enc, 0, 1, &cfg, &mut tracker).is_err());
    assert!(decode_ccitt(&[], &mut dec, 0, 1, &mut cfg).is_err());
    assert!(encode_ccitt(&[0; 1], &mut enc, 16, 1, &cfg, &mut tracker).is_err());
    assert!(decode_ccitt(&[], &mut dec[..1], 16, 1, &mut cfg).is_err());
    assert!(encode_ccitt(&[], &mut enc, u32::MAX, u32::MAX, &cfg, &mut tracker).is_err());
    assert!(decode_ccitt(&[], &mut dec, u32::MAX, u32::MAX, &mut cfg).is_err());

    let mut bad_scheme = CcittConfig::new(1);
    assert!(encode_ccitt(&[0; 2], &mut enc, 8, 1, &bad_scheme, &mut tracker).is_err());
    assert!(decode_ccitt(&[], &mut dec, 8, 1, &mut bad_scheme).is_err());
    let bad_fill = CcittConfig::new(COMPRESSION_CCITTRLE).with_fill_order(9);
    assert!(encode_ccitt(&[0; 2], &mut enc, 8, 1, &bad_fill, &mut tracker).is_err());
    let bad_photo = CcittConfig::new(COMPRESSION_CCITTRLE).with_photometric(2);
    assert!(encode_ccitt(&[0; 2], &mut enc, 8, 1, &bad_photo, &mut tracker).is_err());

    // Self-contained differential test against /usr/bin/tiffcp (if present on host) using temp_dir().
    if std::path::Path::new("/usr/bin/tiffcp").exists() {
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        let raw_p = dir.join(format!("libtiff_rs_ccitt_raw_{pid}.tif"));
        let g4_p = dir.join(format!("libtiff_rs_ccitt_g4_{pid}.tif"));

        // Minimal 16x2 uncompressed Classic TIFF (MINISWHITE, 1-bpp, 1 strip of 4 bytes at offset 128)
        let w = 16_u32;
        let h = 2_u32;
        let pixels = [0xff_u8, 0x00, 0x55, 0xaa];
        let mut tif = vec![0_u8; 132];
        tif[0..2].copy_from_slice(b"II");
        tif[2..4].copy_from_slice(&42_u16.to_le_bytes());
        tif[4..8].copy_from_slice(&8_u32.to_le_bytes());
        let tags_ifd: [(u16, u16, u32, u32); 8] = [
            (256, 4, 1, w),
            (257, 4, 1, h),
            (258, 3, 1, 1),
            (259, 3, 1, 1), // NONE
            (262, 3, 1, 0), // MINISWHITE
            (273, 4, 1, 128),
            (278, 4, 1, h),
            (279, 4, 1, 4),
        ];
        tif[8..10].copy_from_slice(&(tags_ifd.len() as u16).to_le_bytes());
        for (idx, (t, dt, cnt, val)) in tags_ifd.iter().enumerate() {
            let off = 10 + idx * 12;
            tif[off..off + 2].copy_from_slice(&t.to_le_bytes());
            tif[off + 2..off + 4].copy_from_slice(&dt.to_le_bytes());
            tif[off + 4..off + 8].copy_from_slice(&cnt.to_le_bytes());
            tif[off + 8..off + 12].copy_from_slice(&val.to_le_bytes());
        }
        tif[128..132].copy_from_slice(&pixels);
        std::fs::write(&raw_p, &tif).unwrap();

        let status = Command::new("/usr/bin/tiffcp")
            .args(["-c", "g4", raw_p.to_str().unwrap(), g4_p.to_str().unwrap()])
            .status()
            .unwrap();
        assert!(status.success());

        let g4_bytes = std::fs::read(&g4_p).unwrap();
        let _ = std::fs::remove_file(&raw_p);
        let _ = std::fs::remove_file(&g4_p);

        // Locate strip offset & byte count from Classic LE IFD in g4_bytes.
        let ifd_off = u32::from_le_bytes(g4_bytes[4..8].try_into().unwrap()) as usize;
        let count = u16::from_le_bytes(g4_bytes[ifd_off..ifd_off + 2].try_into().unwrap()) as usize;
        let mut strip_off = 0usize;
        let mut strip_len = 0usize;
        for i in 0..count {
            let e = ifd_off + 2 + i * 12;
            let tag = u16::from_le_bytes(g4_bytes[e..e + 2].try_into().unwrap());
            let val = u32::from_le_bytes(g4_bytes[e + 8..e + 12].try_into().unwrap()) as usize;
            if tag == 273 {
                strip_off = val;
            } else if tag == 279 {
                strip_len = val;
            }
        }
        let tiffcp_strip = &g4_bytes[strip_off..strip_off + strip_len];
        let mut dec_buf = [0_u8; 4];
        let mut dcfg = CcittConfig::new(COMPRESSION_CCITTFAX4);
        decode_ccitt(tiffcp_strip, &mut dec_buf, w, h, &mut dcfg).unwrap();
        assert_eq!(dec_buf, pixels);
        assert_eq!(dcfg.bad_fax_lines, 0);

        let mut our_strip = Vec::new();
        encode_ccitt(&pixels, &mut our_strip, w, h, &dcfg, &mut tracker).unwrap();
        assert_eq!(our_strip, tiffcp_strip);
    }
}
