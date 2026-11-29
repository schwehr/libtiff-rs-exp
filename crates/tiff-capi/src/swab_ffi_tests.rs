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

use std::ptr::null_mut;

use super::*;

#[test]
fn test_all_13_swab_and_bitrev_c_exports_including_unaligned() {
    // SAFETY: All backing arrays and odd-offset slices are sized for their respective elements.
    unsafe {
        // Test scalars cleanly at an intentionally odd byte offset (+1) to confirm unaligned safety.
        let mut backing = [0_u8; 32];
        let p = backing.as_mut_ptr().add(1);

        std::ptr::copy_nonoverlapping([0x12_u8, 0x34].as_ptr(), p, 2);
        TIFFSwabShort(p as *mut u16);
        assert_eq!(&backing[1..3], &[0x34, 0x12]);

        std::ptr::copy_nonoverlapping([0x11_u8, 0x22, 0x33, 0x44].as_ptr(), p, 4);
        TIFFSwabLong(p as *mut u32);
        assert_eq!(&backing[1..5], &[0x44, 0x33, 0x22, 0x11]);

        std::ptr::copy_nonoverlapping([1_u8, 2, 3, 4, 5, 6, 7, 8].as_ptr(), p, 8);
        TIFFSwabLong8(p as *mut u64);
        assert_eq!(&backing[1..9], &[8, 7, 6, 5, 4, 3, 2, 1]);

        let f_orig = 123.5_f32;
        std::ptr::copy_nonoverlapping(f_orig.to_ne_bytes().as_ptr(), p, 4);
        TIFFSwabFloat(p as *mut f32);
        let mut f_expect = f_orig.to_ne_bytes();
        f_expect.reverse();
        assert_eq!(&backing[1..5], &f_expect);

        let d_orig = -987.25_f64;
        std::ptr::copy_nonoverlapping(d_orig.to_ne_bytes().as_ptr(), p, 8);
        TIFFSwabDouble(p as *mut f64);
        let mut d_expect = d_orig.to_ne_bytes();
        d_expect.reverse();
        assert_eq!(&backing[1..9], &d_expect);

        // Arrays & triples.
        let mut s_arr = [0x0102_u16, 0x0304];
        TIFFSwabArrayOfShort(s_arr.as_mut_ptr(), 2);
        assert_eq!(s_arr, [0x0201_u16, 0x0403]);

        let mut trips = [1_u8, 2, 3, 4, 5, 6];
        TIFFSwabArrayOfTriples(trips.as_mut_ptr(), 2);
        assert_eq!(trips, [3, 2, 1, 6, 5, 4]);

        let mut l_arr = [0x1122_3344_u32, 0x5566_7788];
        TIFFSwabArrayOfLong(l_arr.as_mut_ptr(), 2);
        assert_eq!(l_arr, [0x4433_2211, 0x8877_6655]);

        let mut l8_arr = [0x0102_0304_0506_0708_u64];
        TIFFSwabArrayOfLong8(l8_arr.as_mut_ptr(), 1);
        assert_eq!(l8_arr, [0x0807_0605_0403_0201]);

        let mut f_arr = [1.0_f32, -2.0];
        let mut f_swapped_expect: [[u8; 4]; 2] = [f_arr[0].to_ne_bytes(), f_arr[1].to_ne_bytes()];
        f_swapped_expect[0].reverse();
        f_swapped_expect[1].reverse();
        TIFFSwabArrayOfFloat(f_arr.as_mut_ptr(), 2);
        assert_eq!(
            [f_arr[0].to_ne_bytes(), f_arr[1].to_ne_bytes()],
            f_swapped_expect
        );
        TIFFSwabArrayOfFloat(f_arr.as_mut_ptr(), 2);
        assert_eq!(f_arr, [1.0_f32, -2.0]);

        let mut d_arr = [3.5_f64, -4.25];
        let mut d_swapped_expect: [[u8; 8]; 2] = [d_arr[0].to_ne_bytes(), d_arr[1].to_ne_bytes()];
        d_swapped_expect[0].reverse();
        d_swapped_expect[1].reverse();
        TIFFSwabArrayOfDouble(d_arr.as_mut_ptr(), 2);
        assert_eq!(
            [d_arr[0].to_ne_bytes(), d_arr[1].to_ne_bytes()],
            d_swapped_expect
        );
        TIFFSwabArrayOfDouble(d_arr.as_mut_ptr(), 2);
        assert_eq!(d_arr, [3.5_f64, -4.25]);

        // Bit reversal and lookup tables.
        let mut bits = [0b1011_0001_u8, 0b0000_1111];
        TIFFReverseBits(bits.as_mut_ptr(), 2);
        assert_eq!(bits, [0b1000_1101_u8, 0b1111_0000]);

        let id_tbl = TIFFGetBitRevTable(0);
        let rev_tbl = TIFFGetBitRevTable(1);
        assert_eq!(*id_tbl.add(0x12), 0x12);
        assert_eq!(*rev_tbl.add(0x80), 0x01);

        // Null pointers, n <= 0, and overflow lengths are safe no-ops.
        TIFFSwabShort(null_mut());
        TIFFSwabLong(null_mut());
        TIFFSwabLong8(null_mut());
        TIFFSwabFloat(null_mut());
        TIFFSwabDouble(null_mut());
        TIFFSwabArrayOfShort(s_arr.as_mut_ptr(), 0);
        TIFFSwabArrayOfLong8(l8_arr.as_mut_ptr(), TmsizeT::MAX);
        TIFFReverseBits(null_mut(), 5);
    }
}
