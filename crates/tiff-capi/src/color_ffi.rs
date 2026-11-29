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

//! LibTIFF C ABI CIE L*a*b*, YCbCr, and SGI LogLuv public color conversion functions
//! (`tif_color.c` & `tif_luv.c`).

use std::ffi::{c_int, c_long};
use std::mem::size_of;

use tiff_core::color::{
    logl10_from_y, logl10_to_y, logl16_from_y, logl16_to_y, logluv24_from_xyz, logluv24_to_xyz,
    logluv32_from_xyz, logluv32_to_xyz, uv_decode as core_uv_decode, uv_encode as core_uv_encode,
    xyz_to_rgb24, ycbcr_to_rgb_with_tables, YCbCrToRgb,
};

use crate::handle::{
    ffi_guard_int, ffi_guard_neg1, ffi_guard_val, ffi_guard_void, CTiffCieLabToRgb,
    CTiffDisplay, CTiffYCbCrToRgb,
};

#[cfg(test)]
#[path = "color_ffi_tests.rs"]
mod color_ffi_tests;

const _: () = assert!(size_of::<c_int>() == size_of::<i32>());

/// C ABI `TIFFCIELabToRGBInit`: initializes `cielab` in place without stack/heap allocation.
/// Returns `0` on success or `-1` on null arguments.
///
/// # Safety
///
/// When non-null, `cielab` must point to writable storage for `CTiffCieLabToRgb`, `display` to a
/// readable `CTiffDisplay`, and `ref_white` to 3 readable `f32` values.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFCIELabToRGBInit(
    cielab: *mut CTiffCieLabToRgb,
    display: *const CTiffDisplay,
    ref_white: *mut f32,
) -> c_int {
    ffi_guard_neg1(|| {
        if cielab.is_null() || display.is_null() || ref_white.is_null() {
            return -1;
        }
        // SAFETY: Caller guarantees `display` points to a valid `CTiffDisplay` and `ref_white`
        // holds 3 `f32` values.
        let (disp, rw) = unsafe {
            let rw_slice = std::slice::from_raw_parts(ref_white, 3);
            (*display, [rw_slice[0], rw_slice[1], rw_slice[2]])
        };
        // SAFETY: Zero-initialize `cielab` first so possibly uninitialized C caller memory becomes
        // initialized before creating `&mut CTiffCieLabToRgb` in place.
        unsafe {
            std::ptr::write_bytes(cielab as *mut u8, 0, size_of::<CTiffCieLabToRgb>());
            (&mut *cielab).init_in_place(&disp, &rw);
        }
        0
    })
}

/// C ABI `TIFFCIELabToXYZ`: converts 8-bit CIE `L*a*b*` to CIE XYZ floats.
///
/// # Safety
///
/// When non-null, `cielab` must be initialized and `x`/`y`/`z` must be writable floats.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFCIELabToXYZ(
    cielab: *mut CTiffCieLabToRgb,
    l: u32,
    a: i32,
    b: i32,
    x: *mut f32,
    y: *mut f32,
    z: *mut f32,
) {
    ffi_guard_void(|| {
        if cielab.is_null() {
            return;
        }
        // SAFETY: `cielab` checked non-null; output pointers checked before each write.
        let state = unsafe { &*cielab };
        let (vx, vy, vz) = state.cielab_to_xyz(l, a, b);
        if !x.is_null() {
            // SAFETY: Non-null caller out pointer.
            unsafe { *x = vx };
        }
        if !y.is_null() {
            // SAFETY: Non-null caller out pointer.
            unsafe { *y = vy };
        }
        if !z.is_null() {
            // SAFETY: Non-null caller out pointer.
            unsafe { *z = vz };
        }
    });
}

/// C ABI `TIFFXYZToRGB`: converts CIE XYZ floats into display RGB integer channels.
///
/// # Safety
///
/// When non-null, `cielab` must be initialized and `r`/`g`/`b` must be writable `u32` slots.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFXYZToRGB(
    cielab: *mut CTiffCieLabToRgb,
    x: f32,
    y: f32,
    z: f32,
    r: *mut u32,
    g: *mut u32,
    b: *mut u32,
) {
    ffi_guard_void(|| {
        if cielab.is_null() {
            return;
        }
        // SAFETY: `cielab` checked non-null; output pointers checked before each write.
        let state = unsafe { &*cielab };
        let (vr, vg, vb) = state.xyz_to_rgb(x, y, z);
        if !r.is_null() {
            // SAFETY: Non-null caller out pointer.
            unsafe { *r = vr };
        }
        if !g.is_null() {
            // SAFETY: Non-null caller out pointer.
            unsafe { *g = vg };
        }
        if !b.is_null() {
            // SAFETY: Non-null caller out pointer.
            unsafe { *b = vb };
        }
    });
}

/// C ABI `TIFFYCbCrToRGBInit`: populates `clamptab` and the five 256-entry lookup tables directly
/// inside the caller's trailing buffer following `CTiffYCbCrToRgb` with zero extra heap allocation.
///
/// # Safety
///
/// When non-null, `ycbcr` must point to a buffer sized per `tiffio.h` (`roundup(sizeof, sizeof(long))`
/// plus trailing LUTs), `luma` to 3 floats, and `ref_black_white` to 6 floats.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFYCbCrToRGBInit(
    ycbcr: *mut CTiffYCbCrToRgb,
    luma: *mut f32,
    ref_black_white: *mut f32,
) -> c_int {
    ffi_guard_neg1(|| {
        if ycbcr.is_null() || luma.is_null() || ref_black_white.is_null() {
            return -1;
        }
        // SAFETY: Caller supplies `f32[3]` luma and `f32[6]` reference black/white arrays.
        let (luma_arr, rbw_arr) = unsafe {
            let l_s = std::slice::from_raw_parts(luma, 3);
            let r_s = std::slice::from_raw_parts(ref_black_white, 6);
            (
                [l_s[0], l_s[1], l_s[2]],
                [r_s[0], r_s[1], r_s[2], r_s[3], r_s[4], r_s[5]],
            )
        };
        let state = YCbCrToRgb::init_lenient(&luma_arr, &rbw_arr);

        let align_long = size_of::<c_long>();
        let trailing_off = size_of::<CTiffYCbCrToRgb>().div_ceil(align_long) * align_long;

        // SAFETY: Per `tiffio.h` contract, caller allocated `roundup(sizeof(TIFFYCbCrToRGB), sizeof(long))`
        // plus `4 * 256 * sizeof(u8) + 2 * 256 * sizeof(c_int) + 3 * 256 * sizeof(i32)` bytes at `ycbcr`.
        unsafe {
            let clamp_base = (ycbcr as *mut u8).add(trailing_off);
            std::ptr::write_bytes(clamp_base, 0, 256);
            let clamp_mid = clamp_base.add(256);
            for i in 0..256_usize {
                *clamp_mid.add(i) = i as u8;
            }
            std::ptr::write_bytes(clamp_mid.add(256), 255, 2 * 256);

            let cr_r_ptr = clamp_mid.add(3 * 256) as *mut c_int;
            let cb_b_ptr = cr_r_ptr.add(256);
            let cr_g_ptr = cb_b_ptr.add(256);
            let cb_g_ptr = cr_g_ptr.add(256);
            let y_ptr = cb_g_ptr.add(256);

            std::ptr::copy_nonoverlapping(state.cr_r_tab().as_ptr() as *const c_int, cr_r_ptr, 256);
            std::ptr::copy_nonoverlapping(state.cb_b_tab().as_ptr() as *const c_int, cb_b_ptr, 256);
            std::ptr::copy_nonoverlapping(state.cr_g_tab().as_ptr(), cr_g_ptr, 256);
            std::ptr::copy_nonoverlapping(state.cb_g_tab().as_ptr(), cb_g_ptr, 256);
            std::ptr::copy_nonoverlapping(state.y_tab().as_ptr(), y_ptr, 256);

            (*ycbcr).clamptab = clamp_mid;
            (*ycbcr).cr_r_tab = cr_r_ptr;
            (*ycbcr).cb_b_tab = cb_b_ptr;
            (*ycbcr).cr_g_tab = cr_g_ptr;
            (*ycbcr).cb_g_tab = cb_g_ptr;
            (*ycbcr).y_tab = y_ptr;
        }
        0
    })
}

/// C ABI `TIFFYCbCrtoRGB`: converts a single YCbCr triple using tables initialized by
/// [`TIFFYCbCrToRGBInit`].
///
/// # Safety
///
/// When non-null, `ycbcr` must have been initialized by `TIFFYCbCrToRGBInit` and `r`/`g`/`b` must
/// be writable `u32` slots.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFYCbCrtoRGB(
    ycbcr: *mut CTiffYCbCrToRgb,
    y: u32,
    cb: i32,
    cr: i32,
    r: *mut u32,
    g: *mut u32,
    b: *mut u32,
) {
    ffi_guard_void(|| {
        if ycbcr.is_null() {
            return;
        }
        // SAFETY: `ycbcr` is non-null; table pointers are checked non-null before forming 256-entry refs.
        let tbl = unsafe { &*ycbcr };
        if tbl.y_tab.is_null()
            || tbl.cr_r_tab.is_null()
            || tbl.cb_b_tab.is_null()
            || tbl.cr_g_tab.is_null()
            || tbl.cb_g_tab.is_null()
        {
            return;
        }
        // SAFETY: Valid 256-entry arrays populated by `TIFFYCbCrToRGBInit`.
        let (y_tab, cr_r_tab, cb_b_tab, cr_g_tab, cb_g_tab) = unsafe {
            (
                &*(tbl.y_tab as *const [i32; 256]),
                &*(tbl.cr_r_tab as *const [i32; 256]),
                &*(tbl.cb_b_tab as *const [i32; 256]),
                &*(tbl.cr_g_tab as *const [i32; 256]),
                &*(tbl.cb_g_tab as *const [i32; 256]),
            )
        };
        let (vr, vg, vb) = ycbcr_to_rgb_with_tables(
            y, cb, cr, y_tab, cr_r_tab, cb_b_tab, cr_g_tab, cb_g_tab,
        );
        if !r.is_null() {
            // SAFETY: Non-null caller out pointer.
            unsafe { *r = vr };
        }
        if !g.is_null() {
            // SAFETY: Non-null caller out pointer.
            unsafe { *g = vg };
        }
        if !b.is_null() {
            // SAFETY: Non-null caller out pointer.
            unsafe { *b = vb };
        }
    });
}

/// C ABI `LogL16toY`: converts 16-bit signed SGI LogL to CIE luminance Y.
#[no_mangle]
pub extern "C-unwind" fn LogL16toY(l16: c_int) -> f64 {
    ffi_guard_val(0.0, || logl16_to_y(l16))
}

/// C ABI `LogL10toY`: converts 10-bit SGI LogL to CIE luminance Y.
#[no_mangle]
pub extern "C-unwind" fn LogL10toY(l10: c_int) -> f64 {
    ffi_guard_val(0.0, || logl10_to_y(l10))
}

/// C ABI `LogL16fromY`: converts CIE luminance Y to 16-bit signed SGI LogL.
#[no_mangle]
pub extern "C-unwind" fn LogL16fromY(y: f64, em: c_int) -> c_int {
    ffi_guard_int(|| logl16_from_y(y, em))
}

/// C ABI `LogL10fromY`: converts CIE luminance Y to 10-bit SGI LogL (`0..=1023`).
#[no_mangle]
pub extern "C-unwind" fn LogL10fromY(y: f64, em: c_int) -> c_int {
    ffi_guard_int(|| logl10_from_y(y, em))
}

/// C ABI `XYZtoRGB24`: converts CIE XYZ floats to 24-bit RGB bytes `[r, g, b]`.
///
/// # Safety
///
/// When non-null, `xyz` must point to 3 readable `f32`s and `rgb` to 3 writable bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn XYZtoRGB24(xyz: *mut f32, rgb: *mut u8) {
    ffi_guard_void(|| {
        if xyz.is_null() || rgb.is_null() {
            return;
        }
        // SAFETY: Caller supplies 3-element `xyz` input and 3-byte `rgb` output buffers.
        unsafe {
            let s = std::slice::from_raw_parts(xyz, 3);
            let out = xyz_to_rgb24(&[s[0], s[1], s[2]]);
            std::ptr::copy_nonoverlapping(out.as_ptr(), rgb, 3);
        }
    });
}

/// C ABI `uv_decode`: decodes a 14-bit LogLuv `(u', v')` code (`0..=16288`).
/// Returns `0` on success or `-1` on out-of-range input or null pointer.
///
/// # Safety
///
/// Non-null `u` and `v` pointers must be valid writable `f64` destinations.
#[no_mangle]
pub unsafe extern "C-unwind" fn uv_decode(u: *mut f64, v: *mut f64, ind: c_int) -> c_int {
    ffi_guard_neg1(|| match core_uv_decode(ind) {
        Some((du, dv)) => {
            if !u.is_null() {
                // SAFETY: Non-null caller out pointer.
                unsafe { *u = du };
            }
            if !v.is_null() {
                // SAFETY: Non-null caller out pointer.
                unsafe { *v = dv };
            }
            0
        }
        None => -1,
    })
}

/// C ABI `uv_encode`: encodes CIE 1976 `(u', v')` chromaticity into a 14-bit code.
#[no_mangle]
pub extern "C-unwind" fn uv_encode(u: f64, v: f64, em: c_int) -> c_int {
    ffi_guard_neg1(|| core_uv_encode(u, v, em))
}

/// C ABI `LogLuv24toXYZ`: unpacks a 24-bit SGI LogLuv pixel into 3 CIE XYZ floats.
///
/// # Safety
///
/// Non-null `xyz` must point to 3 writable `f32` elements.
#[no_mangle]
pub unsafe extern "C-unwind" fn LogLuv24toXYZ(encoded: u32, xyz: *mut f32) {
    ffi_guard_void(|| {
        if xyz.is_null() {
            return;
        }
        let out = logluv24_to_xyz(encoded);
        // SAFETY: Caller guarantees `xyz` points to 3 writable `f32` elements.
        unsafe { std::ptr::copy_nonoverlapping(out.as_ptr(), xyz, 3) };
    });
}

/// C ABI `LogLuv32toXYZ`: unpacks a 32-bit SGI LogLuv pixel into 3 CIE XYZ floats.
///
/// # Safety
///
/// Non-null `xyz` must point to 3 writable `f32` elements.
#[no_mangle]
pub unsafe extern "C-unwind" fn LogLuv32toXYZ(encoded: u32, xyz: *mut f32) {
    ffi_guard_void(|| {
        if xyz.is_null() {
            return;
        }
        let out = logluv32_to_xyz(encoded);
        // SAFETY: Caller guarantees `xyz` points to 3 writable `f32` elements.
        unsafe { std::ptr::copy_nonoverlapping(out.as_ptr(), xyz, 3) };
    });
}

/// C ABI `LogLuv24fromXYZ`: packs 3 CIE XYZ floats into a 24-bit SGI LogLuv pixel.
///
/// # Safety
///
/// Non-null `xyz` must point to 3 readable `f32` elements.
#[no_mangle]
pub unsafe extern "C-unwind" fn LogLuv24fromXYZ(xyz: *mut f32, em: c_int) -> u32 {
    ffi_guard_val(0, || {
        if xyz.is_null() {
            return 0;
        }
        // SAFETY: Caller guarantees `xyz` points to 3 readable `f32` elements.
        let s = unsafe { std::slice::from_raw_parts(xyz, 3) };
        logluv24_from_xyz(&[s[0], s[1], s[2]], em)
    })
}

/// C ABI `LogLuv32fromXYZ`: packs 3 CIE XYZ floats into a 32-bit SGI LogLuv pixel.
///
/// # Safety
///
/// Non-null `xyz` must point to 3 readable `f32` elements.
#[no_mangle]
pub unsafe extern "C-unwind" fn LogLuv32fromXYZ(xyz: *mut f32, em: c_int) -> u32 {
    ffi_guard_val(0, || {
        if xyz.is_null() {
            return 0;
        }
        // SAFETY: Caller guarantees `xyz` points to 3 readable `f32` elements.
        let s = unsafe { std::slice::from_raw_parts(xyz, 3) };
        logluv32_from_xyz(&[s[0], s[1], s[2]], em)
    })
}
