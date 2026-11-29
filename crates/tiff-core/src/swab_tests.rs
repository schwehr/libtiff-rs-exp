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
fn test_scalar_swab() {
    let mut v16 = 0x1234_u16;
    swab_u16(&mut v16);
    assert_eq!(v16, 0x3412_u16);
    swab_u16(&mut v16);
    assert_eq!(v16, 0x1234_u16);

    let mut v32 = 0x1234_5678_u32;
    swab_u32(&mut v32);
    assert_eq!(v32, 0x7856_3412_u32);
    swab_u32(&mut v32);
    assert_eq!(v32, 0x1234_5678_u32);

    let mut v64 = 0x0102_0304_0506_0708_u64;
    swab_u64(&mut v64);
    assert_eq!(v64, 0x0807_0605_0403_0201_u64);
    swab_u64(&mut v64);
    assert_eq!(v64, 0x0102_0304_0506_0708_u64);

    let mut vf32 = 123.456_f32;
    let orig_f32_bits = vf32.to_bits();
    swab_f32(&mut vf32);
    assert_eq!(vf32.to_bits(), orig_f32_bits.swap_bytes());
    swab_f32(&mut vf32);
    assert_eq!(vf32.to_bits(), orig_f32_bits);

    let mut snan32 = f32::from_bits(0x7f80_1234);
    swab_f32(&mut snan32);
    assert_eq!(snan32.to_bits(), 0x3412_807f);
    swab_f32(&mut snan32);
    assert_eq!(snan32.to_bits(), 0x7f80_1234);

    let mut vf64 = -98765.4321_f64;
    let orig_f64_bits = vf64.to_bits();
    swab_f64(&mut vf64);
    assert_eq!(vf64.to_bits(), orig_f64_bits.swap_bytes());
    swab_f64(&mut vf64);
    assert_eq!(vf64.to_bits(), orig_f64_bits);

    let mut snan64 = f64::from_bits(0x7ff0_0000_0000_1234);
    swab_f64(&mut snan64);
    assert_eq!(snan64.to_bits(), 0x3412_0000_0000_f07f);
    swab_f64(&mut snan64);
    assert_eq!(snan64.to_bits(), 0x7ff0_0000_0000_1234);
}

#[test]
fn test_array_swab_empty_single_multi() {
    let mut empty16: [u16; 0] = [];
    swab_array_of_u16(&mut empty16);

    let mut one16 = [0xabcd_u16];
    swab_array_of_u16(&mut one16);
    assert_eq!(one16, [0xcdab_u16]);

    let mut arr16: Vec<u16> = (0..73).map(|i| 0x0100 + i).collect();
    let expected16: Vec<u16> = arr16.iter().map(|v| v.swap_bytes()).collect();
    swab_array_of_u16(&mut arr16);
    assert_eq!(arr16, expected16);

    let mut empty32: [u32; 0] = [];
    swab_array_of_u32(&mut empty32);

    let mut one32 = [0x0102_0304_u32];
    swab_array_of_u32(&mut one32);
    assert_eq!(one32, [0x0403_0201_u32]);

    let mut arr32: Vec<u32> = (0..67).map(|i| 0x1122_3300 + i).collect();
    let expected32: Vec<u32> = arr32.iter().map(|v| v.swap_bytes()).collect();
    swab_array_of_u32(&mut arr32);
    assert_eq!(arr32, expected32);

    let mut empty64: [u64; 0] = [];
    swab_array_of_u64(&mut empty64);

    let mut one64 = [0x0102_0304_0506_0708_u64];
    swab_array_of_u64(&mut one64);
    assert_eq!(one64, [0x0807_0605_0403_0201_u64]);

    let mut arr64: Vec<u64> = (0..65).map(|i| 0x0102_0304_0506_0700 + i).collect();
    let expected64: Vec<u64> = arr64.iter().map(|v| v.swap_bytes()).collect();
    swab_array_of_u64(&mut arr64);
    assert_eq!(arr64, expected64);

    let mut empty_f32: [f32; 0] = [];
    swab_array_of_f32(&mut empty_f32);
    let mut one_f32 = [-0.0_f32];
    swab_array_of_f32(&mut one_f32);
    assert_eq!(one_f32[0].to_bits(), (-0.0_f32).to_bits().swap_bytes());

    let mut arr_f32 = [1.0_f32, -2.5_f32, -0.0_f32, f32::INFINITY, f32::NEG_INFINITY];
    let expected_f32: Vec<u32> = arr_f32.iter().map(|v| v.to_bits().swap_bytes()).collect();
    swab_array_of_f32(&mut arr_f32);
    assert_eq!(
        arr_f32.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        expected_f32
    );

    let mut empty_f64: [f64; 0] = [];
    swab_array_of_f64(&mut empty_f64);
    let mut one_f64 = [f64::INFINITY];
    swab_array_of_f64(&mut one_f64);
    assert_eq!(one_f64[0].to_bits(), f64::INFINITY.to_bits().swap_bytes());

    let mut arr_f64 = [core::f64::consts::PI, -1e-12_f64, -0.0_f64, f64::NEG_INFINITY];
    let expected_f64: Vec<u64> = arr_f64.iter().map(|v| v.to_bits().swap_bytes()).collect();
    swab_array_of_f64(&mut arr_f64);
    assert_eq!(
        arr_f64.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        expected_f64
    );
}

#[test]
fn test_swab_triples_and_byte_groups() {
    let mut empty: [u8; 0] = [];
    swab_array_of_triples(&mut empty);
    swab_16bit_data(&mut empty);
    swab_32bit_data(&mut empty);
    swab_64bit_data(&mut empty);

    let mut short1 = [0xaa];
    swab_array_of_triples(&mut short1);
    swab_16bit_data(&mut short1);
    assert_eq!(short1, [0xaa]);

    let mut short3 = [0xaa, 0xbb, 0xcc];
    swab_32bit_data(&mut short3);
    swab_64bit_data(&mut short3);
    assert_eq!(short3, [0xaa, 0xbb, 0xcc]);

    let mut triples_with_tail: Vec<u8> = (0..101).collect();
    let expected_triples: Vec<u8> = triples_with_tail
        .chunks(3)
        .flat_map(|c| {
            if c.len() == 3 {
                vec![c[2], c[1], c[0]]
            } else {
                c.to_vec()
            }
        })
        .collect();
    swab_array_of_triples(&mut triples_with_tail);
    assert_eq!(triples_with_tail, expected_triples);

    let mut b16: Vec<u8> = (0..131).collect();
    let exp16: Vec<u8> = b16
        .chunks(2)
        .flat_map(|c| if c.len() == 2 { vec![c[1], c[0]] } else { c.to_vec() })
        .collect();
    swab_16bit_data(&mut b16);
    assert_eq!(b16, exp16);

    let mut b32: Vec<u8> = (0..133).collect();
    let exp32: Vec<u8> = b32
        .chunks(4)
        .flat_map(|c| {
            if c.len() == 4 {
                vec![c[3], c[2], c[1], c[0]]
            } else {
                c.to_vec()
            }
        })
        .collect();
    swab_32bit_data(&mut b32);
    assert_eq!(b32, exp32);

    let mut b64: Vec<u8> = (0..139).collect();
    let exp64: Vec<u8> = b64
        .chunks(8)
        .flat_map(|c| {
            if c.len() == 8 {
                let mut v = c.to_vec();
                v.reverse();
                v
            } else {
                c.to_vec()
            }
        })
        .collect();
    swab_64bit_data(&mut b64);
    assert_eq!(b64, exp64);
}

#[test]
fn test_bit_rev_tables_and_reverse_bits() {
    assert_eq!(build_no_bit_rev_table(), NO_BIT_REV_TABLE);
    assert_eq!(build_bit_rev_table(), BIT_REV_TABLE);
    for i in 0..=255u8 {
        assert_eq!(NO_BIT_REV_TABLE[i as usize], i);
        assert_eq!(BIT_REV_TABLE[i as usize], i.reverse_bits());
    }
    assert!(core::ptr::eq(get_bit_rev_table(true), &BIT_REV_TABLE));
    assert!(core::ptr::eq(get_bit_rev_table(false), &NO_BIT_REV_TABLE));

    let mut empty: [u8; 0] = [];
    reverse_bits(&mut empty);

    let mut one = [0b1011_0001];
    reverse_bits(&mut one);
    assert_eq!(one, [0b1000_1101]);

    let mut all: Vec<u8> = (0..=255).collect();
    reverse_bits(&mut all);
    for (i, &b) in all.iter().enumerate() {
        assert_eq!(b, (i as u8).reverse_bits());
    }
    reverse_bits(&mut all);
    assert_eq!(all, (0..=255u8).collect::<Vec<_>>());
}
