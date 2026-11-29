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

use std::ffi::{c_int, c_long};
use std::mem::{size_of, MaybeUninit};
use std::ptr::{null, null_mut};

use tiff_core::color::{TiffDisplay, D65_X0, D65_Y0, D65_Z0, SGILOGENCODE_NODITHER};

use super::*;

#[test]
fn test_cielab_and_ycbcr_ffi_zero_alloc_trailing_layout() {
    let display = TiffDisplay::srgb();
    let mut ref_white = [D65_X0, D65_Y0, D65_Z0];

    // Use MaybeUninit (leaving caller buffer filled with garbage 0xA5) to confirm safe in-place init.
    let mut raw_cielab: MaybeUninit<CTiffCieLabToRgb> = MaybeUninit::uninit();
    // SAFETY: Caller supplies properly sized `MaybeUninit<CTiffCieLabToRgb>` and stack out variables.
    unsafe {
        std::ptr::write_bytes(
            raw_cielab.as_mut_ptr() as *mut u8,
            0xA5,
            size_of::<CTiffCieLabToRgb>(),
        );
        assert_eq!(TIFFCIELabToRGBInit(null_mut(), &display, ref_white.as_mut_ptr()), -1);
        assert_eq!(TIFFCIELabToRGBInit(raw_cielab.as_mut_ptr(), null(), ref_white.as_mut_ptr()), -1);
        assert_eq!(TIFFCIELabToRGBInit(raw_cielab.as_mut_ptr(), &display, null_mut()), -1);
        assert_eq!(
            TIFFCIELabToRGBInit(raw_cielab.as_mut_ptr(), &display, ref_white.as_mut_ptr()),
            0
        );

        let cielab_ptr = raw_cielab.as_mut_ptr();
        let (mut x, mut y, mut z) = (0.0_f32, 0.0_f32, 0.0_f32);
        TIFFCIELabToXYZ(cielab_ptr, 255, 0, 0, &mut x, &mut y, &mut z);
        assert!((y - D65_Y0).abs() < 0.1);
        TIFFCIELabToXYZ(null_mut(), 0, 0, 0, &mut x, &mut y, &mut z);
        TIFFCIELabToXYZ(cielab_ptr, 0, 0, 0, null_mut(), null_mut(), null_mut());

        let (mut r, mut g, mut b) = (0_u32, 0_u32, 0_u32);
        TIFFXYZToRGB(cielab_ptr, x, y, z, &mut r, &mut g, &mut b);
        assert!(r >= 250 && g >= 250 && b >= 250);
        TIFFXYZToRGB(null_mut(), x, y, z, &mut r, &mut g, &mut b);
        TIFFXYZToRGB(cielab_ptr, x, y, z, null_mut(), null_mut(), null_mut());
    }

    // Allocate caller trailing YCbCr buffer aligned as `CTiffYCbCrToRgb` matching `tiffio.h`.
    let align_long = size_of::<c_long>();
    let header_bytes = size_of::<CTiffYCbCrToRgb>().div_ceil(align_long) * align_long;
    let total_bytes = header_bytes + 4 * 256 + 2 * 256 * size_of::<c_int>() + 3 * 256 * size_of::<i32>();
    let words = total_bytes.div_ceil(size_of::<usize>());
    let mut backing = vec![0_usize; words];
    let ycbcr_ptr = backing.as_mut_ptr() as *mut CTiffYCbCrToRgb;

    let mut luma = [0.299_f32, 0.587_f32, 0.114_f32];
    let mut rbw = [0.0_f32, 255.0, 128.0, 255.0, 128.0, 255.0];
    // SAFETY: `backing` allocates `header_bytes + trailing LUTs` with `usize` alignment >= `c_long`.
    unsafe {
        assert_eq!(TIFFYCbCrToRGBInit(null_mut(), luma.as_mut_ptr(), rbw.as_mut_ptr()), -1);
        assert_eq!(TIFFYCbCrToRGBInit(ycbcr_ptr, null_mut(), rbw.as_mut_ptr()), -1);
        assert_eq!(TIFFYCbCrToRGBInit(ycbcr_ptr, luma.as_mut_ptr(), null_mut()), -1);
        assert_eq!(TIFFYCbCrToRGBInit(ycbcr_ptr, luma.as_mut_ptr(), rbw.as_mut_ptr()), 0);

        let buf_start = ycbcr_ptr as usize;
        let buf_end = buf_start + total_bytes;
        let tbl = &*ycbcr_ptr;
        assert!(tbl.clamptab as usize >= buf_start + header_bytes + 256);
        assert!(tbl.clamptab as usize <= buf_end);
        assert!((tbl.y_tab as usize) + 256 * size_of::<i32>() <= buf_end);
        // Verify clamptab clamping sentinels [-256..0) == 0, [0..256) == identity, [256..768) == 255.
        assert_eq!(*tbl.clamptab.offset(-1), 0);
        assert_eq!(*tbl.clamptab.add(123), 123);
        assert_eq!(*tbl.clamptab.add(300), 255);

        let (mut r, mut g, mut b) = (0_u32, 0_u32, 0_u32);
        TIFFYCbCrtoRGB(ycbcr_ptr, 200, 128, 128, &mut r, &mut g, &mut b);
        assert!((r as i32 - 200).abs() <= 1);
        assert!((g as i32 - 200).abs() <= 1);
        assert!((b as i32 - 200).abs() <= 1);

        TIFFYCbCrtoRGB(null_mut(), 0, 0, 0, &mut r, &mut g, &mut b);
        let mut zeroed_ycbcr: CTiffYCbCrToRgb = std::mem::zeroed();
        TIFFYCbCrtoRGB(&mut zeroed_ycbcr, 0, 0, 0, &mut r, &mut g, &mut b);
        TIFFYCbCrtoRGB(ycbcr_ptr, 0, 0, 0, null_mut(), null_mut(), null_mut());
    }
}

#[test]
fn test_all_11_logluv_public_c_exports() {
    // SAFETY: All float/byte pointers reference valid stack arrays or are intentionally null-tested.
    unsafe {
        let l16 = LogL16fromY(0.5, SGILOGENCODE_NODITHER);
        let y16 = LogL16toY(l16);
        assert!((y16 - 0.5).abs() < 0.01);

        let l10 = LogL10fromY(0.5, SGILOGENCODE_NODITHER);
        let y10 = LogL10toY(l10);
        assert!((y10 - 0.5).abs() < 0.02);

        let code = uv_encode(0.21, 0.47, SGILOGENCODE_NODITHER);
        assert!(code >= 0);
        let (mut u, mut v) = (0.0_f64, 0.0_f64);
        assert_eq!(uv_decode(&mut u, &mut v, code), 0);
        assert!((u - 0.21).abs() < 0.01);
        assert!((v - 0.47).abs() < 0.01);
        assert_eq!(uv_decode(&mut u, &mut v, -1), -1);
        assert_eq!(uv_decode(null_mut(), null_mut(), code), 0);

        let mut xyz = [0.25_f32, 0.30, 0.28];
        let p24 = LogLuv24fromXYZ(xyz.as_mut_ptr(), SGILOGENCODE_NODITHER);
        let mut out24 = [0.0_f32; 3];
        LogLuv24toXYZ(p24, out24.as_mut_ptr());
        assert!((out24[1] - 0.30).abs() < 0.02);

        let p32 = LogLuv32fromXYZ(xyz.as_mut_ptr(), SGILOGENCODE_NODITHER);
        let mut out32 = [0.0_f32; 3];
        LogLuv32toXYZ(p32, out32.as_mut_ptr());
        assert!((out32[1] - 0.30).abs() < 0.01);

        let mut rgb = [0_u8; 3];
        XYZtoRGB24(out32.as_mut_ptr(), rgb.as_mut_ptr());
        assert!(rgb.iter().any(|&c| c > 0));

        // Null pointer guards.
        assert_eq!(LogLuv24fromXYZ(null_mut(), 0), 0);
        assert_eq!(LogLuv32fromXYZ(null_mut(), 0), 0);
        LogLuv24toXYZ(p24, null_mut());
        LogLuv32toXYZ(p32, null_mut());
        XYZtoRGB24(null_mut(), rgb.as_mut_ptr());
        XYZtoRGB24(out32.as_mut_ptr(), null_mut());
    }
}
