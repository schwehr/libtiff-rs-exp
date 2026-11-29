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

//! Byte-swapping and bit-reversal helpers matching upstream LibTIFF `tif_swab.c`.

const fn build_no_bit_rev_table() -> [u8; 256] {
    let mut t = [0_u8; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = i as u8;
        i += 1;
    }
    t
}

const fn build_bit_rev_table() -> [u8; 256] {
    let mut t = [0_u8; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = (i as u8).reverse_bits();
        i += 1;
    }
    t
}

/// Lookup table that leaves byte bit-ordering unchanged (`0..=255`).
pub static NO_BIT_REV_TABLE: [u8; 256] = build_no_bit_rev_table();

/// Lookup table that reverses bits within each byte (`0..=255`).
pub static BIT_REV_TABLE: [u8; 256] = build_bit_rev_table();

/// Returns `&BIT_REV_TABLE` when `reversed` is true, or `&NO_BIT_REV_TABLE` otherwise,
/// matching `TIFFGetBitRevTable`.
#[inline]
pub fn get_bit_rev_table(reversed: bool) -> &'static [u8; 256] {
    if reversed {
        &BIT_REV_TABLE
    } else {
        &NO_BIT_REV_TABLE
    }
}

/// Reverses the bit order of each byte in `bytes` in place, matching `TIFFReverseBits`.
#[inline]
pub fn reverse_bits(bytes: &mut [u8]) {
    for b in bytes.iter_mut() {
        *b = b.reverse_bits();
    }
}

/// Byte-swaps a 16-bit unsigned integer in place, matching `TIFFSwabShort`.
#[inline]
pub fn swab_u16(value: &mut u16) {
    *value = value.swap_bytes();
}

/// Byte-swaps a 32-bit unsigned integer in place, matching `TIFFSwabLong`.
#[inline]
pub fn swab_u32(value: &mut u32) {
    *value = value.swap_bytes();
}

/// Byte-swaps a 64-bit unsigned integer in place, matching `TIFFSwabLong8`.
#[inline]
pub fn swab_u64(value: &mut u64) {
    *value = value.swap_bytes();
}

/// Byte-swaps a 32-bit IEEE float in place, matching `TIFFSwabFloat`.
#[inline]
pub fn swab_f32(value: &mut f32) {
    *value = f32::from_bits(value.to_bits().swap_bytes());
}

/// Byte-swaps a 64-bit IEEE float in place, matching `TIFFSwabDouble`.
#[inline]
pub fn swab_f64(value: &mut f64) {
    *value = f64::from_bits(value.to_bits().swap_bytes());
}

/// Byte-swaps a slice of 16-bit integers in place, matching `TIFFSwabArrayOfShort`.
#[inline]
pub fn swab_array_of_u16(values: &mut [u16]) {
    for value in values.iter_mut() {
        swab_u16(value);
    }
}

/// Byte-swaps each complete 3-byte triple in `bytes` in place, matching `TIFFSwabArrayOfTriples`.
/// Trailing incomplete bytes (when `bytes.len()` is not a multiple of 3) are left unchanged.
#[inline]
pub fn swab_array_of_triples(bytes: &mut [u8]) {
    for chunk in bytes.chunks_exact_mut(3) {
        chunk.swap(0, 2);
    }
}

/// Byte-swaps a slice of 32-bit integers in place, matching `TIFFSwabArrayOfLong`.
#[inline]
pub fn swab_array_of_u32(values: &mut [u32]) {
    for value in values.iter_mut() {
        swab_u32(value);
    }
}

/// Byte-swaps a slice of 64-bit integers in place, matching `TIFFSwabArrayOfLong8`.
#[inline]
pub fn swab_array_of_u64(values: &mut [u64]) {
    for value in values.iter_mut() {
        swab_u64(value);
    }
}

/// Byte-swaps a slice of 32-bit IEEE floats in place, matching `TIFFSwabArrayOfFloat`.
#[inline]
pub fn swab_array_of_f32(values: &mut [f32]) {
    for value in values.iter_mut() {
        swab_f32(value);
    }
}

/// Byte-swaps a slice of 64-bit IEEE floats in place, matching `TIFFSwabArrayOfDouble`.
#[inline]
pub fn swab_array_of_f64(values: &mut [f64]) {
    for value in values.iter_mut() {
        swab_f64(value);
    }
}

/// Byte-swaps complete 2-byte elements in an unaligned byte buffer, matching `_TIFFSwab16BitData`.
#[inline]
pub fn swab_16bit_data(bytes: &mut [u8]) {
    for chunk in bytes.chunks_exact_mut(2) {
        let arr: [u8; 2] = [chunk[0], chunk[1]];
        chunk.copy_from_slice(&u16::from_ne_bytes(arr).swap_bytes().to_ne_bytes());
    }
}

/// Byte-swaps complete 4-byte elements in an unaligned byte buffer, matching `_TIFFSwab32BitData`.
#[inline]
pub fn swab_32bit_data(bytes: &mut [u8]) {
    for chunk in bytes.chunks_exact_mut(4) {
        let arr: [u8; 4] = [chunk[0], chunk[1], chunk[2], chunk[3]];
        chunk.copy_from_slice(&u32::from_ne_bytes(arr).swap_bytes().to_ne_bytes());
    }
}

/// Byte-swaps complete 8-byte elements in an unaligned byte buffer, matching `_TIFFSwab64BitData`.
#[inline]
pub fn swab_64bit_data(bytes: &mut [u8]) {
    for chunk in bytes.chunks_exact_mut(8) {
        let arr: [u8; 8] = [
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ];
        chunk.copy_from_slice(&u64::from_ne_bytes(arr).swap_bytes().to_ne_bytes());
    }
}

#[cfg(test)]
#[path = "swab_tests.rs"]
mod swab_tests;
