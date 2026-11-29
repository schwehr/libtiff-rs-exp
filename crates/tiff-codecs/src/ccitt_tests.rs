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

#[test]
fn test_ccitt_defaults_yres_no_2d_pad_and_strip_rtc() {
    let rle = CcittConfig::new(COMPRESSION_CCITTRLE);
    assert_ne!(rle.fax_mode & FAXMODE_NORTC, 0);
    assert_ne!(rle.fax_mode & FAXMODE_NOEOL, 0);
    assert_ne!(rle.fax_mode & FAXMODE_BYTEALIGN, 0);

    let rlew = CcittConfig::new(COMPRESSION_CCITTRLEW);
    assert_ne!(rlew.fax_mode & FAXMODE_NORTC, 0);
    assert_ne!(rlew.fax_mode & FAXMODE_NOEOL, 0);
    assert_ne!(rlew.fax_mode & FAXMODE_WORDALIGN, 0);

    let lo = CcittConfig::new(COMPRESSION_CCITTFAX3).with_y_resolution(150.0);
    assert_eq!(lo.g3_2d_k, 2);
    let hi = CcittConfig::new(COMPRESSION_CCITTFAX3).with_y_resolution(200.0);
    assert_eq!(hi.g3_2d_k, 4);

    // 2D/G4 rows must NEVER be byte/word aligned even if FAXMODE_BYTEALIGN/WORDALIGN is set.
    let g4_pad = CcittConfig::new(COMPRESSION_CCITTFAX4).with_fax_mode(FAXMODE_WORDALIGN);
    let g4_std = CcittConfig::new(COMPRESSION_CCITTFAX4);
    assert_eq!(g4_pad.row_alignment(), 0);
    let g3_2d_pad = CcittConfig::new(COMPRESSION_CCITTFAX3)
        .with_group3_options(GROUP3OPT_2DENCODING)
        .with_fax_mode(FAXMODE_CLASSIC | FAXMODE_WORDALIGN);
    assert_eq!(g3_2d_pad.row_alignment(), 0);

    let mut tracker = AllocTracker::default();
    let img = [0xff_u8, 0x00, 0xaa, 0x55];
    let (mut e1, mut e2) = (Vec::new(), Vec::new());
    encode_ccitt(&img, &mut e1, 16, 2, &g4_pad, &mut tracker).unwrap();
    encode_ccitt(&img, &mut e2, 16, 2, &g4_std, &mut tracker).unwrap();
    assert_eq!(e1, e2);

    // Multi-strip G3-2D with FAXMODE_CLASSIC suppresses RTC when emit_rtc=false.
    let g3_2d_cls = CcittConfig::new(COMPRESSION_CCITTFAX3)
        .with_group3_options(GROUP3OPT_2DENCODING)
        .with_fax_mode(FAXMODE_CLASSIC);
    let (mut no_rtc, mut with_rtc) = (Vec::new(), Vec::new());
    encode_ccitt_strip(&img, &mut no_rtc, 16, 2, &g3_2d_cls, false, &mut tracker).unwrap();
    encode_ccitt_strip(&img, &mut with_rtc, 16, 2, &g3_2d_cls, true, &mut tracker).unwrap();
    assert!(with_rtc.len() > no_rtc.len());
    let mut dec = [0_u8; 4];
    decode_ccitt_tracked(&no_rtc, &mut dec, 16, 2, &g3_2d_cls, &mut tracker).unwrap();
    assert_eq!(dec, img);
}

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
    let mut tracker = AllocTracker::default();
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

    // Rejected when GROUP4OPT_UNCOMPRESSED is not set (0 decoded lines -> Err in Fax4Decode).
    let cfg_no = CcittConfig::new(COMPRESSION_CCITTFAX4);
    let mut out_no = [0_u8; 3];
    assert!(decode_ccitt_tracked(&bits, &mut out_no, 20, 1, &cfg_no, &mut tracker).is_err());

    // Decoded accurately when GROUP4OPT_UNCOMPRESSED is set (cfg remains unmutated).
    let cfg_yes = CcittConfig::new(COMPRESSION_CCITTFAX4)
        .with_group4_options(GROUP4OPT_UNCOMPRESSED);
    let mut out_yes = [0_u8; 3];
    decode_ccitt_tracked(&bits, &mut out_yes, 20, 1, &cfg_yes, &mut tracker).unwrap();
    assert_eq!(cfg_yes.bad_fax_lines, 0);
    // Expected pixels: 1 01 001 0001 00001 00000 = 1010_0100 0100_0010 0000_0000 = a4 42 00
    assert_eq!(out_yes, [0xa4, 0x42, 0x00]);

    // Uncompressed exit cleanly at x == 0 (`a0 = -1`): escape(10) + `0000001` + `T=0` + `V(0)` -> all-white 16px!
    let mut bx0 = Vec::new();
    let (mut ax0, mut ux0) = (0_u8, 0_u8);
    push_bits(&mut bx0, &mut ax0, &mut ux0, 0x0f, 10); // escape
    push_bits(&mut bx0, &mut ax0, &mut ux0, 0x01, 7); // exit `0000001`
    push_bits(&mut bx0, &mut ax0, &mut ux0, 0x00, 1); // T = 0 (white)
    push_bits(&mut bx0, &mut ax0, &mut ux0, 0x01, 1); // V(0) -> width=16
    if ux0 > 0 {
        bx0.push(ax0 << (8 - ux0));
    }
    let mut out_x0 = [0xaa_u8; 2];
    decode_ccitt_tracked(&bx0, &mut out_x0, 16, 1, &cfg_yes, &mut tracker).unwrap();
    assert_eq!(out_x0, [0x00, 0x00]);

    // Uncompressed `> 11` zeros + `1` mid-row in G3-2D -> PrematureEol preserves partial row & decodes next row!
    let mut b_u_eol = Vec::new();
    let (mut aue, mut uue) = (0_u8, 0_u8);
    push_bits(&mut b_u_eol, &mut aue, &mut uue, 0x01, 12); // EOL row 0
    push_bits(&mut b_u_eol, &mut aue, &mut uue, 0x00, 1); // 2D tag = 0
    push_bits(&mut b_u_eol, &mut aue, &mut uue, 0x0f, 10); // uncompressed escape
    push_bits(&mut b_u_eol, &mut aue, &mut uue, 0x01, 1); // black px0
    push_bits(&mut b_u_eol, &mut aue, &mut uue, 0x00, 12); // 12 zeros (> 11)
    push_bits(&mut b_u_eol, &mut aue, &mut uue, 0x01, 1); // finishing `1` -> PrematureEol
    // Row 1 immediately starts WITHOUT extra EOL: tag=1 + W0(00110101) + B16(0000010111)
    push_bits(&mut b_u_eol, &mut aue, &mut uue, 0x01, 1);
    push_bits(&mut b_u_eol, &mut aue, &mut uue, 0x35, 8);
    push_bits(&mut b_u_eol, &mut aue, &mut uue, 0x17, 10);
    if uue > 0 {
        b_u_eol.push(aue << (8 - uue));
    }
    let cfg_2d_u = CcittConfig::new(COMPRESSION_CCITTFAX3)
        .with_group3_options(GROUP3OPT_2DENCODING | GROUP3OPT_UNCOMPRESSED);
    let mut out_ue = [0_u8; 4];
    decode_ccitt_tracked(&b_u_eol, &mut out_ue, 16, 2, &cfg_2d_u, &mut tracker).unwrap();
    assert_eq!(out_ue, [0x80, 0x00, 0xff, 0xff]);

    // Test uncompressed exit (`00000001` + T=0/1) mid-row then V(0) to EOL on 16-pixel row:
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
    let cfg2 = CcittConfig::new(COMPRESSION_CCITTFAX4).with_group4_options(GROUP4OPT_UNCOMPRESSED);
    let mut out2 = [0_u8; 4];
    decode_ccitt_tracked(&b2, &mut out2, 16, 2, &cfg2, &mut tracker).unwrap();
    assert_eq!(out2, [0xff, 0xff, 0x80, 0x00]);
}

#[test]
fn test_ccitt_bad_fax_line_recovery_and_edge_errors() {
    let mut tracker = AllocTracker::default();

    // 1. G3 1D 3 rows with middle row corrupted (EOLs preserved: 00 01 a8 | 00 01 7f 05 c0 | 01 a8).
    // LibTIFF CLEANUP_RUNS preserves partial pixels (`0x30`) on row 1, AND compat shim sets bad_fax_lines=1.
    let g3_bad_mid = [0x00_u8, 0x01, 0xa8, 0x00, 0x01, 0x7f, 0x05, 0xc0, 0x01, 0xa8];
    let mut cfg = CcittConfig::new(COMPRESSION_CCITTFAX3).with_group3_options(GROUP3OPT_FILLBITS);
    let mut out = [0xff_u8; 6];
    decode_ccitt(&g3_bad_mid, &mut out, 16, 3, &mut cfg).unwrap();
    assert_eq!(out, [0x00, 0x00, 0x30, 0x00, 0x00, 0x00]);
    assert_eq!(cfg.bad_fax_lines, 1);
    assert_eq!(cfg.consecutive_bad_fax_lines, 1);
    assert_eq!(cfg.clean_fax_data, CLEANFAXDATA_REGENERATED);

    // 1b. PrematureEol mid-row MUST NOT skip the next valid scanline (`BUG-043`) AND decode_ccitt_tracked
    // leaves pre-existing stats tags untouched.
    // G3-1D: Row0 = EOL + W2(0111) + B2(11) + EOL (Sym::Eol in decode_huff_run!), Row1 = W0(00110101) + B16(0000010111) + EOL.
    let mut peol_1d = Vec::new();
    let (mut acc, mut used) = (0_u8, 0_u8);
    push_bits(&mut peol_1d, &mut acc, &mut used, 0x01, 12);
    push_bits(&mut peol_1d, &mut acc, &mut used, 0x07, 4); // W2
    push_bits(&mut peol_1d, &mut acc, &mut used, 0x03, 2); // B2
    push_bits(&mut peol_1d, &mut acc, &mut used, 0x01, 12); // EOL -> PrematureEol!
    push_bits(&mut peol_1d, &mut acc, &mut used, 0x35, 8); // W0
    push_bits(&mut peol_1d, &mut acc, &mut used, 0x17, 10); // B16
    push_bits(&mut peol_1d, &mut acc, &mut used, 0x01, 12); // trailing EOL
    if used > 0 {
        peol_1d.push(acc << (8 - used));
    }
    let immutable_cfg = CcittConfig::new(COMPRESSION_CCITTFAX3);
    let mut out_peol = [0_u8; 4];
    decode_ccitt_tracked(&peol_1d, &mut out_peol, 16, 2, &immutable_cfg, &mut tracker).unwrap();
    assert_eq!(out_peol, [0x30, 0x00, 0xff, 0xff]);
    assert_eq!(immutable_cfg.bad_fax_lines, 0);

    // Also test Sym::Eol arriving on BLACK run (`W2 + EOL`, hitting ccitt.rs:1144 in black table).
    let mut peol_blk = Vec::new();
    (acc, used) = (0, 0);
    push_bits(&mut peol_blk, &mut acc, &mut used, 0x01, 12);
    push_bits(&mut peol_blk, &mut acc, &mut used, 0x07, 4); // W2
    push_bits(&mut peol_blk, &mut acc, &mut used, 0x01, 12); // EOL inside black huff run!
    push_bits(&mut peol_blk, &mut acc, &mut used, 0x35, 8); // W0
    push_bits(&mut peol_blk, &mut acc, &mut used, 0x17, 10); // B16
    if used > 0 {
        peol_blk.push(acc << (8 - used));
    }
    let mut out_peol_b = [0xff_u8; 4];
    decode_ccitt_tracked(&peol_blk, &mut out_peol_b, 16, 2, &immutable_cfg, &mut tracker).unwrap();
    assert_eq!(out_peol_b, [0x00, 0x00, 0xff, 0xff]);

    // G3-2D PrematureEol BOTH in Mode2D::Eol and inside Mode2D::Horizontal!
    let mut peol_2d = Vec::new();
    (acc, used) = (0, 0);
    push_bits(&mut peol_2d, &mut acc, &mut used, 0x01, 12); // EOL row0
    push_bits(&mut peol_2d, &mut acc, &mut used, 0x01, 1); // 1D tag=1
    push_bits(&mut peol_2d, &mut acc, &mut used, 0x35, 8); // W0
    push_bits(&mut peol_2d, &mut acc, &mut used, 0x17, 10); // B16
    push_bits(&mut peol_2d, &mut acc, &mut used, 0x01, 12); // EOL row1
    push_bits(&mut peol_2d, &mut acc, &mut used, 0x00, 1); // 2D tag=0
    push_bits(&mut peol_2d, &mut acc, &mut used, 0x01, 3); // H mode
    push_bits(&mut peol_2d, &mut acc, &mut used, 0x07, 4); // W2
    push_bits(&mut peol_2d, &mut acc, &mut used, 0x03, 2); // B2
    push_bits(&mut peol_2d, &mut acc, &mut used, 0x01, 12); // Mode2D::Eol
    // Row 2 starts cleanly without double EOL: 1D B16
    push_bits(&mut peol_2d, &mut acc, &mut used, 0x01, 1); // 1D tag=1
    push_bits(&mut peol_2d, &mut acc, &mut used, 0x35, 8);
    push_bits(&mut peol_2d, &mut acc, &mut used, 0x17, 10);
    if used > 0 {
        peol_2d.push(acc << (8 - used));
    }
    let cfg_2d = CcittConfig::new(COMPRESSION_CCITTFAX3).with_group3_options(GROUP3OPT_2DENCODING);
    let mut out_peol_2d = [0_u8; 6];
    decode_ccitt_tracked(&peol_2d, &mut out_peol_2d, 16, 3, &cfg_2d, &mut tracker).unwrap();
    assert_eq!(out_peol_2d, [0xff, 0xff, 0x30, 0x00, 0xff, 0xff]);

    // Also G3-2D PrematureEol INSIDE Horizontal black run (`001 + W2 + EOL`), followed by row 2 V(0) (`1`, reusing partial row 1 as ref_row!):
    let mut peol_2d_h = Vec::new();
    (acc, used) = (0, 0);
    push_bits(&mut peol_2d_h, &mut acc, &mut used, 0x01, 12); // EOL row0
    push_bits(&mut peol_2d_h, &mut acc, &mut used, 0x01, 1); // 1D B16
    push_bits(&mut peol_2d_h, &mut acc, &mut used, 0x35, 8);
    push_bits(&mut peol_2d_h, &mut acc, &mut used, 0x17, 10);
    push_bits(&mut peol_2d_h, &mut acc, &mut used, 0x01, 12); // EOL row1
    push_bits(&mut peol_2d_h, &mut acc, &mut used, 0x00, 1); // 2D
    push_bits(&mut peol_2d_h, &mut acc, &mut used, 0x01, 3); // H mode
    push_bits(&mut peol_2d_h, &mut acc, &mut used, 0x07, 4); // W2 (00)
    push_bits(&mut peol_2d_h, &mut acc, &mut used, 0x01, 12); // EOL inside black H!
    push_bits(&mut peol_2d_h, &mut acc, &mut used, 0x01, 1); // Row 2 tag=1 + W2 + B14 -> distinct pattern
    push_bits(&mut peol_2d_h, &mut acc, &mut used, 0x07, 4); // W2
    push_bits(&mut peol_2d_h, &mut acc, &mut used, 0x07, 8); // B14
    if used > 0 {
        peol_2d_h.push(acc << (8 - used));
    }
    let mut out_2d_h = [0xff_u8; 6];
    decode_ccitt_tracked(&peol_2d_h, &mut out_2d_h, 16, 3, &cfg_2d, &mut tracker).unwrap();
    assert_eq!(out_2d_h, [0xff, 0xff, 0x00, 0x00, 0x3f, 0xff]);

    // 2. G3-1D missing initial EOL + premature EOF on trailing lines -> Ok with zeros & compat bad_fax_lines=3.
    let g3_garb = [0xff_u8, 0x00, 0x10];
    let mut out3 = [0xaa_u8; 6];
    let mut compat_cfg = CcittConfig::new(COMPRESSION_CCITTFAX3);
    decode_ccitt(&g3_garb, &mut out3, 16, 3, &mut compat_cfg).unwrap();
    assert_eq!(out3, [0_u8; 6]);
    assert_eq!(compat_cfg.bad_fax_lines, 3);
    assert_eq!(compat_cfg.consecutive_bad_fax_lines, 3);
    assert_eq!(compat_cfg.clean_fax_data, CLEANFAXDATA_REGENERATED);

    // 3. NOEOL corrupted mid-row records UNCLEAN in compat shim; premature EOF returns Err!
    let mut cfg_noeol = CcittConfig::new(COMPRESSION_CCITTRLE);
    let mut out_rle = [0xaa_u8; 4];
    assert!(decode_ccitt_tracked(&[0x00, 0x00], &mut out_rle, 16, 2, &cfg_noeol, &mut tracker).is_err());
    // Corrupted row 0 (`W0` + invalid 8-zero prefix `00 80` spanning 17 bits -> 3 bytes) followed by clean row 1 (`0x35, 0x05, 0xc0`):
    let rle_bad_then_ok = [0x35, 0x00, 0x80, 0x35, 0x05, 0xc0];
    decode_ccitt(&rle_bad_then_ok, &mut out_rle, 16, 2, &mut cfg_noeol).unwrap();
    assert_eq!(cfg_noeol.bad_fax_lines, 1);
    assert_eq!(cfg_noeol.clean_fax_data, CLEANFAXDATA_UNCLEAN);
    assert_eq!(&out_rle[2..4], &[0xff, 0xff]);

    // 4. G3-2D premature EOF (in sync_eol AND at tag-bit EOF `[0x00, 0x10]`) MUST return Err!
    let mut out_2d = [0_u8; 4];
    assert!(decode_ccitt_tracked(&[0x00, 0x10], &mut out_2d, 16, 2, &cfg_2d, &mut tracker).is_err());
    assert!(decode_ccitt_tracked(&[0x00, 0x10], &mut out_2d[..2], 16, 1, &cfg_2d, &mut tracker).is_err());
    assert!(decode_ccitt_tracked(&[0xff, 0xff], &mut out_2d[..2], 16, 1, &cfg_2d, &mut tracker).is_err());

    // G3-1D premature EOL on row 0 without further rows succeeds (`[0x00, 0x10, 0x00, 0x10]` for 1 row).
    let mut out_eol1d = [0_u8; 2];
    decode_ccitt_tracked(&[0x00, 0x10, 0x00, 0x10], &mut out_eol1d, 16, 1, &immutable_cfg, &mut tracker).unwrap();

    // 5. G4: 0 decoded lines MUST return Err; >= 1 decoded lines returns Ok and preserves partial row!
    let cfg_g4 = CcittConfig::new(COMPRESSION_CCITTFAX4).with_group4_options(GROUP4OPT_UNCOMPRESSED);
    let mut out_g4 = [0_u8; 2];
    for bad_stream in [
        &[0x00, 0x10][..],       // Premature EOL in 2D
        &[0x02, 0x00][..],       // Invalid uncompressed escape (`00000010...`)
        &[0x00, 0x80][..],       // Invalid 7-zero 2D sequence
        &[0x03, 0xc0, 0x04][..], // zeros == 11 + 1 inside uncompressed segment -> PrematureEol
        &[0x03, 0xc0, 0x00, 0x40][..], // >11 zeros inside uncompressed segment -> PrematureEol
        &[0x03, 0xc0, 0x00][..], // Truncated inside uncompressed segment -> Eof
        &[0x03, 0xd5, 0x01][..], // Truncated exit `T` bit -> Eof
        &[0x03, 0xc2, 0x00][..], // Uncompressed exit at x == 0 (`a0 = -1`) then invalid
        &[0x20][..],             // Horizontal mode truncated
        &[0x60][..],             // Vert(+1) past width=16 when b1 == 16 (`target > width`)
        &[0x40][..],             // V(-1) when b1 == 0? Note b1=16 here, EOF after V(-1)
        &[0x00, 0x00][..],       // Trailing 16 zeros (EOL EOF)
        &[0x00][..],
        &[0x02][..],
        &[0x04][..],
        &[0x08][..],
    ] {
        assert!(
            decode_ccitt_tracked(bad_stream, &mut out_g4, 16, 1, &cfg_g4, &mut tracker).is_err(),
            "expected Err for 0-line G4 stream {bad_stream:02x?}"
        );
    }

    // G4 with row 0 valid (all black H(0,16)) and row 1 hitting PrematureEol / BadCode / Eof returns Ok!
    let mut g4_r0_then_bad = Vec::new();
    (acc, used) = (0, 0);
    push_bits(&mut g4_r0_then_bad, &mut acc, &mut used, 0x01, 3); // H
    push_bits(&mut g4_r0_then_bad, &mut acc, &mut used, 0x35, 8); // W0
    push_bits(&mut g4_r0_then_bad, &mut acc, &mut used, 0x17, 10); // B16
    push_bits(&mut g4_r0_then_bad, &mut acc, &mut used, 0x01, 3); // row1 H
    push_bits(&mut g4_r0_then_bad, &mut acc, &mut used, 0x07, 4); // W2
    push_bits(&mut g4_r0_then_bad, &mut acc, &mut used, 0x03, 2); // B2 -> partial 0x30, 0x00!
    // Append EOFB vs BadCode vs EOF:
    let mut r0_peol = g4_r0_then_bad.clone();
    let (mut a1, mut u1) = (acc, used);
    push_bits(&mut r0_peol, &mut a1, &mut u1, 0x01, 12);
    if u1 > 0 { r0_peol.push(a1 << (8 - u1)); }
    let mut out_2r = [0xaa_u8; 6];
    decode_ccitt_tracked(&r0_peol, &mut out_2r, 16, 3, &cfg_g4, &mut tracker).unwrap();
    assert_eq!(out_2r, [0xff, 0xff, 0x30, 0x00, 0xaa, 0xaa]);

    let mut r0_eof = g4_r0_then_bad.clone();
    if used > 0 { r0_eof.push(acc << (8 - used)); }
    let mut out_2r_eof = [0xaa_u8; 4];
    decode_ccitt_tracked(&r0_eof, &mut out_2r_eof, 16, 2, &cfg_g4, &mut tracker).unwrap();
    assert_eq!(out_2r_eof, [0xff, 0xff, 0x30, 0x00]);

    let mut r0_bad = g4_r0_then_bad;
    push_bits(&mut r0_bad, &mut acc, &mut used, 0x02, 8); // bad escape
    if used > 0 { r0_bad.push(acc << (8 - used)); }
    let mut out_2r_bad = [0xaa_u8; 4];
    decode_ccitt_tracked(&r0_bad, &mut out_2r_bad, 16, 2, &cfg_g4, &mut tracker).unwrap();
    assert_eq!(out_2r_bad, [0xff, 0xff, 0x30, 0x00]);

    // Pass mode finishing row when ref_row is all white (b1 == width -> b2 = width): Ok!
    decode_ccitt_tracked(&[0x10], &mut out_g4, 16, 1, &cfg_g4, &mut tracker).unwrap();
    assert_eq!(out_g4, [0x00, 0x00]);

    // V(-1) when b1 == 0 hits checked_add_signed(0, -1) -> None -> BadCode!
    // Row 0: H(0,16) (ref=all black -> b1 at start of row 1 with cur_color=white is 0!). Row 1: V(-1) (`010`).
    let mut v_neg = Vec::new();
    (acc, used) = (0, 0);
    push_bits(&mut v_neg, &mut acc, &mut used, 0x01, 3);
    push_bits(&mut v_neg, &mut acc, &mut used, 0x35, 8);
    push_bits(&mut v_neg, &mut acc, &mut used, 0x17, 10);
    push_bits(&mut v_neg, &mut acc, &mut used, 0x02, 3); // V(-1) on b1==0!
    if used > 0 {
        v_neg.push(acc << (8 - used));
    }
    let mut out_vneg = [0_u8; 4];
    decode_ccitt_tracked(&v_neg, &mut out_vneg, 16, 2, &cfg_g4, &mut tracker).unwrap();
    assert_eq!(&out_vneg[..2], &[0xff, 0xff]);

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
        assert!(decode_ccitt_tracked(&buf, &mut o32, 32, 1, &cfg_g4, &mut tracker).is_err());
    }

    // Uncompressed segment terminating row exact on width=2 via 2 white pixels (`001` -> skips `*x < width` black pixel).
    let mut out_u2 = [0_u8; 1];
    decode_ccitt_tracked(&[0x03, 0xc8], &mut out_u2, 2, 1, &cfg_g4, &mut tracker).unwrap();
    assert_eq!(out_u2, [0x00]);

    // Huffman LUT partial-prefix EOF (`00000001` = 8 bits prefix of EXT_MAKEUP in G3-1D white & black)
    // and G4 H black-run error after valid white run (`001 + W2 + bad`), plus tight AllocTracker for decode/encode white_ref.
    assert!(decode_ccitt_tracked(&[0x01], &mut out_u2, 8, 1, &cfg_noeol, &mut tracker).is_err());
    assert!(decode_ccitt_tracked(&[0x35, 0x01], &mut out_u2, 8, 1, &cfg_noeol, &mut tracker).is_err());
    // Black invalid code (`00000000 1000` -> 8 zeros + 1 inside finish_eol_after_zeros -> InvalidCode):
    let mut cfg_blk_inv = CcittConfig::new(COMPRESSION_CCITTRLE);
    let mut out_bi = [0_u8; 2];
    decode_ccitt(&[0x35, 0x00, 0x80], &mut out_bi, 8, 1, &mut cfg_blk_inv).unwrap();
    assert_eq!(cfg_blk_inv.bad_fax_lines, 1);

    let opts_tiny = OpenOptions::new().with_max_cumulated_mem_alloc(1);
    let mut tight_w = AllocTracker::new(&opts_tiny);
    assert!(encode_ccitt(&[0; 2], &mut Vec::new(), 16, 1, &cfg_g4, &mut tight_w).is_err());
    assert!(decode_ccitt_tracked(&[0x10], &mut [0; 2], 16, 1, &cfg_g4, &mut tight_w).is_err());
    assert!(checked_mul_err(usize::MAX, 2, COMPRESSION_CCITTFAX4).is_err());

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
        let mut saw_oom = false;
        for cap in [0_usize, 4, 8, 12, 16, 20, 24, 28, 32, 48, 64] {
            let opts = OpenOptions::new().with_max_cumulated_mem_alloc(cap);
            let mut tight = AllocTracker::new(&opts);
            let mut o = Vec::with_capacity(cap.min(16));
            let init_cap = o.capacity();
            match encode_ccitt(&big_in, &mut o, big_w, 4, &cfg_oom, &mut tight) {
                Ok(()) => {}
                Err(e) => {
                    assert!(matches!(e, TiffError::AllocationLimitExceeded { .. }));
                    saw_oom = true;
                }
            }
            tight.record_free(o.capacity() - init_cap);
            assert_eq!(tight.current_cumulated(), 0);
        }
        assert!(saw_oom);
    }

    // G4 `V(-2)` underflow (`Some(a1) < x`) when `x > 0` (row 0 = B2+W6 -> 0xc0; row 1 = V(+1) then V(-2) -> a1=0 < x=1)
    let g4_underflow = [0x26, 0xbf, 0x30, 0x80];
    let mut out_u = [0_u8; 2];
    decode_ccitt_tracked(&g4_underflow, &mut out_u, 8, 2, &cfg_g4, &mut tracker).unwrap();
    assert_eq!(out_u[0], 0xc0);

    // G4 H mode black-run error after valid white-run (row 0 -> Err!)
    assert!(decode_ccitt_tracked(&[0x20 | (0x07 << 1), 0x00], &mut out_u, 8, 1, &cfg_g4, &mut tracker).is_err());

    // Truncated uncompressed exit `T` bit (`0000001111` + `0000001` EOF -> Err on row 0)
    assert!(decode_ccitt_tracked(&[0x03, 0xc0, 0x40], &mut [0_u8; 2], 16, 1, &cfg_g4, &mut tracker).is_err());
}

#[test]
fn test_ccitt_exhaustive_runs_0_to_5300_and_fuzz() {
    let mut tracker = AllocTracker::default();
    let cfg_rle = CcittConfig::new(COMPRESSION_CCITTRLE);

    // Exhaustive sweep: every white run 0..=5300 and every black run 1..=5300 (specifically covering
    // 1729..=1791 BUG-042 panic range AND 2560+ extended makeups).
    let mut row_w = vec![0_u8; 5302_usize.div_ceil(8)];
    let mut row_b = vec![0_u8; 5302_usize.div_ceil(8)];
    let mut enc = Vec::with_capacity(64);
    let mut dec = vec![0_u8; 5302_usize.div_ceil(8)];

    // Test run = 0 white (1 black pixel of width 1).
    row_w[0] = 0x80;
    encode_ccitt(&row_w[..1], &mut enc, 1, 1, &cfg_rle, &mut tracker).unwrap();
    decode_ccitt_tracked(&enc, &mut dec[..1], 1, 1, &cfg_rle, &mut tracker).unwrap();
    assert_eq!(dec[0], 0x80);

    for run in 1..=5300_usize {
        let w = (run + 1) as u32;
        let rb = (w as usize).div_ceil(8);

        // `run` white pixels followed by 1 black pixel at `run`.
        row_w[..rb].fill(0);
        row_w[run >> 3] |= 1 << (7 - (run & 7));
        enc.clear();
        encode_ccitt(&row_w[..rb], &mut enc, w, 1, &cfg_rle, &mut tracker).unwrap();
        decode_ccitt_tracked(&enc, &mut dec[..rb], w, 1, &cfg_rle, &mut tracker).unwrap();
        assert_eq!(&dec[..rb], &row_w[..rb], "white run={run} mismatch");

        // 1 white pixel at 0 followed by `run` black pixels `1..=run`.
        row_b[..rb].fill(0xff);
        row_b[0] &= 0x7f;
        let tail_bits = (w as usize) & 7;
        if tail_bits != 0 {
            row_b[rb - 1] &= 0xff_u8 << (8 - tail_bits);
        }
        enc.clear();
        encode_ccitt(&row_b[..rb], &mut enc, w, 1, &cfg_rle, &mut tracker).unwrap();
        decode_ccitt_tracked(&enc, &mut dec[..rb], w, 1, &cfg_rle, &mut tracker).unwrap();
        assert_eq!(&dec[..rb], &row_b[..rb], "black run={run} mismatch");
    }
    assert_eq!(cfg_rle.bad_fax_lines, 0);

    // Deterministic truncated-prefix & single-bit-flip fuzz sweep across RLE, RLEW, G3-1D, G3-2D, G4!
    let mut fuzz_src = vec![0_u8; 64 * 4];
    for (i, slot) in fuzz_src.iter_mut().enumerate() {
        *slot = ((i * 73) ^ (i >> 1) ^ 0x5a) as u8;
    }
    for cfg in [
        CcittConfig::new(COMPRESSION_CCITTRLE),
        CcittConfig::new(COMPRESSION_CCITTRLEW),
        CcittConfig::new(COMPRESSION_CCITTFAX3),
        CcittConfig::new(COMPRESSION_CCITTFAX3).with_group3_options(GROUP3OPT_2DENCODING),
        CcittConfig::new(COMPRESSION_CCITTFAX4),
    ] {
        enc.clear();
        encode_ccitt(&fuzz_src, &mut enc, 512, 4, &cfg, &mut tracker).unwrap();
        let mut f_out = vec![0_u8; fuzz_src.len()];
        for trunc in (0..enc.len()).step_by(3) {
            match decode_ccitt_tracked(&enc[..trunc], &mut f_out, 512, 4, &cfg, &mut tracker) {
                Ok(n) => assert_eq!(n, fuzz_src.len()),
                Err(e) => assert!(matches!(e, TiffError::Codec { .. })),
            }
        }
        for byte_i in (0..enc.len()).step_by(4) {
            for bit in [0x01_u8, 0x10, 0x80] {
                let mut flipped = enc.clone();
                flipped[byte_i] ^= bit;
                match decode_ccitt_tracked(&flipped, &mut f_out, 512, 4, &cfg, &mut tracker) {
                    Ok(n) => assert_eq!(n, fuzz_src.len()),
                    Err(e) => assert!(matches!(e, TiffError::Codec { .. })),
                }
            }
        }
    }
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

    // Self-contained differential test against /usr/bin/tiffcp (if present on host) across
    // widths spanning BUG-042 (`1729..=1791`) and `2560+` extended makeups.
    if std::path::Path::new("/usr/bin/tiffcp").exists() {
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        for w in [16_u32, 1729, 1760, 1791, 2560, 2600] {
            let h = 2_u32;
            let rb = (w as usize).div_ceil(8);
            let mut pixels = vec![0_u8; rb * (h as usize)];
            // Row 0: all white (`0x00`), Row 1: all black (`0xff`) masked to `w` (or alternating pattern at w=16).
            if w == 16 {
                pixels.copy_from_slice(&[0xff_u8, 0x00, 0x55, 0xaa]);
            } else {
                pixels[rb..].fill(0xff);
                let tail_bits = (w as usize) & 7;
                if tail_bits != 0 {
                    pixels[rb * 2 - 1] &= 0xff_u8 << (8 - tail_bits);
                }
            }
            struct TempFilesDrop([std::path::PathBuf; 2]);
            impl Drop for TempFilesDrop {
                fn drop(&mut self) {
                    for p in &self.0 {
                        let _ = std::fs::remove_file(p);
                    }
                }
            }
            let raw_p = dir.join(format!("libtiff_rs_ccitt_raw_{pid}_{w}.tif"));
            let g4_p = dir.join(format!("libtiff_rs_ccitt_g4_{pid}_{w}.tif"));
            let _cleanup_guard = TempFilesDrop([raw_p.clone(), g4_p.clone()]);

            let mut tif = vec![0_u8; 128 + pixels.len()];
            tif[0..2].copy_from_slice(b"II");
            tif[2..4].copy_from_slice(&42_u16.to_le_bytes());
            tif[4..8].copy_from_slice(&8_u32.to_le_bytes());
            let tags_ifd: [(u16, u16, u32, u32); 8] = [
                (256, 4, 1, w),
                (257, 4, 1, h),
                (258, 3, 1, 1),
                (259, 3, 1, 1),
                (262, 3, 1, 0),
                (273, 4, 1, 128),
                (278, 4, 1, h),
                (279, 4, 1, pixels.len() as u32),
            ];
            tif[8..10].copy_from_slice(&(tags_ifd.len() as u16).to_le_bytes());
            for (idx, (t, dt, cnt, val)) in tags_ifd.iter().enumerate() {
                let off = 10 + idx * 12;
                tif[off..off + 2].copy_from_slice(&t.to_le_bytes());
                tif[off + 2..off + 4].copy_from_slice(&dt.to_le_bytes());
                tif[off + 4..off + 8].copy_from_slice(&cnt.to_le_bytes());
                tif[off + 8..off + 12].copy_from_slice(&val.to_le_bytes());
            }
            tif[128..].copy_from_slice(&pixels);
            std::fs::write(&raw_p, &tif).unwrap();

            for (opt, scheme) in [("g4", COMPRESSION_CCITTFAX4), ("g3", COMPRESSION_CCITTFAX3)] {
                let status = Command::new("/usr/bin/tiffcp")
                    .args(["-c", opt, raw_p.to_str().unwrap(), g4_p.to_str().unwrap()])
                    .status()
                    .unwrap();
                assert!(status.success());

                let out_tif = std::fs::read(&g4_p).unwrap();
                let ifd_off = u32::from_le_bytes(out_tif[4..8].try_into().unwrap()) as usize;
                let count =
                    u16::from_le_bytes(out_tif[ifd_off..ifd_off + 2].try_into().unwrap()) as usize;
                let mut strip_off = 0usize;
                let mut strip_len = 0usize;
                for i in 0..count {
                    let e = ifd_off + 2 + i * 12;
                    let tag = u16::from_le_bytes(out_tif[e..e + 2].try_into().unwrap());
                    let val = u32::from_le_bytes(out_tif[e + 8..e + 12].try_into().unwrap()) as usize;
                    if tag == 273 {
                        strip_off = val;
                    } else if tag == 279 {
                        strip_len = val;
                    }
                }
                let tiffcp_strip = &out_tif[strip_off..strip_off + strip_len];
                let mut dec_buf = vec![0_u8; pixels.len()];
                let dcfg = CcittConfig::new(scheme);
                decode_ccitt_tracked(tiffcp_strip, &mut dec_buf, w, h, &dcfg, &mut tracker).unwrap();
                assert_eq!(dec_buf, pixels, "tiffcp {opt} decode mismatch w={w}");

                if scheme == COMPRESSION_CCITTFAX4 {
                    let mut our_strip = Vec::new();
                    encode_ccitt(&pixels, &mut our_strip, w, h, &dcfg, &mut tracker).unwrap();
                    assert_eq!(our_strip, tiffcp_strip, "tiffcp g4 encode mismatch w={w}");
                }
            }
            let _ = std::fs::remove_file(&raw_p);
            let _ = std::fs::remove_file(&g4_p);
        }
    }
}

#[test]
fn test_ccitt_64bit_eol_tag_eof_compat_peol_and_oom_edges() {
    let mut tracker = AllocTracker::default();
    let cfg_g3_1d = CcittConfig::new(COMPRESSION_CCITTFAX3);
    let cfg_g3_2d = CcittConfig::new(COMPRESSION_CCITTFAX3).with_group3_options(GROUP3OPT_2DENCODING);

    // 1. `sync_eol` & `finish_eol_after_zeros` hitting `step == 64` (63 zero bits + `1` bit = `[0;7] + [1]`).
    let mut stream_64_huff = vec![0_u8; 7];
    stream_64_huff.push(0x01); // 63 zeros + `1` in sync_eol (step == 64)
    stream_64_huff.push(0x35); // W0 (8 bits -> exact byte boundary!)
    stream_64_huff.extend_from_slice(&[0_u8; 7]);
    stream_64_huff.push(0x01); // 63 zeros + 1 inside BLACK_LUT -> finish_eol_after_zeros step==64!
    let mut compat_cfg = CcittConfig::new(COMPRESSION_CCITTFAX3);
    let mut out_compat = [0_u8; 4];
    decode_ccitt(&stream_64_huff, &mut out_compat, 16, 2, &mut compat_cfg).unwrap();
    assert_eq!(compat_cfg.bad_fax_lines, 2);
    assert_eq!(compat_cfg.clean_fax_data, CLEANFAXDATA_REGENERATED);

    // 2. G3-2D tag-bit EOF (`&[0x00, 0x01]` = 15 zeros + '1' ending exact on byte boundary -> read_bit() None).
    let mut out_2d = [0_u8; 2];
    assert!(decode_ccitt_tracked(&[0x00, 0x01], &mut out_2d, 16, 1, &cfg_g3_2d, &mut tracker).is_err());

    // 3. `checked_ccitt_total` overflow (`rows = u32::MAX, width = 16`) in both encode and decode.
    assert!(encode_ccitt(&[], &mut Vec::new(), 16, u32::MAX, &cfg_g3_1d, &mut tracker).is_err());
    assert!(decode_ccitt_tracked(&[], &mut out_2d, 16, u32::MAX, &cfg_g3_1d, &mut tracker).is_err());

    // 4. Granular AllocTracker sweep (step=1, caps 0..=80) across RLEW, G3-1D-FILLBITS, G3-2D, and wide 3000px white
    // run (`encode_run` >= 2560 EXT_MAKEUP + `write_eol` rem!=0 + `flush_align(2)` + G4 EOFB + G3 RTC) covering every `?`.
    let wide_3000_bytes = 3000_usize.div_ceil(8);
    let mut wide_row = vec![0_u8; wide_3000_bytes * 2];
    wide_row[wide_3000_bytes - 1] = 0x01;
    let wide_cfgs = [
        (CcittConfig::new(COMPRESSION_CCITTRLEW), 3000_u32, 2_u32, wide_row.clone()),
        (
            CcittConfig::new(COMPRESSION_CCITTFAX3)
                .with_group3_options(GROUP3OPT_FILLBITS)
                .with_fax_mode(FAXMODE_CLASSIC),
            3000,
            2,
            wide_row.clone(),
        ),
        (
            CcittConfig::new(COMPRESSION_CCITTFAX3)
                .with_group3_options(GROUP3OPT_2DENCODING | GROUP3OPT_FILLBITS)
                .with_fax_mode(FAXMODE_CLASSIC),
            32,
            3,
            vec![0xff, 0x00, 0xaa, 0x55, 0x0f, 0xf0, 0x33, 0xcc, 0x81, 0x18, 0x42, 0x24],
        ),
        (
            CcittConfig::new(COMPRESSION_CCITTFAX4),
            32,
            3,
            vec![0xff, 0x00, 0xaa, 0x55, 0x0f, 0xf0, 0x33, 0xcc, 0x81, 0x18, 0x42, 0x24],
        ),
    ];
    for (cfg_oom, w, rows, src) in wide_cfgs {
        let mut saw_ok = false;
        let mut saw_err = false;
        for cap in 0_usize..=80 {
            let opts = OpenOptions::new().with_max_cumulated_mem_alloc(cap);
            let mut tight = AllocTracker::new(&opts);
            let mut o = Vec::new();
            match encode_ccitt(&src, &mut o, w, rows, &cfg_oom, &mut tight) {
                Ok(()) => saw_ok = true,
                Err(e) => {
                    assert!(matches!(e, TiffError::AllocationLimitExceeded { .. }));
                    saw_err = true;
                }
            }
            tight.record_free(o.capacity());
            assert_eq!(tight.current_cumulated(), 0);
        }
        assert!(saw_ok && saw_err);
    }
}
