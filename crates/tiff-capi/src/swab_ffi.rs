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

//! LibTIFF C ABI byte-swapping and bit-reversal functions (`tif_swab.c`).
//!
//! Array and scalar swabbing routines operate via unaligned byte slices so C callers passing
//! unaligned TIFF buffers never trigger alignment undefined behavior.

use std::ffi::{c_int, c_uchar};

use tiff_core::swab::{
    get_bit_rev_table, reverse_bits, swab_16bit_data, swab_32bit_data, swab_64bit_data,
    swab_array_of_triples,
};

use crate::handle::{ffi_guard_const_ptr, ffi_guard_void, TmsizeT};

#[cfg(test)]
#[path = "swab_ffi_tests.rs"]
mod swab_ffi_tests;

#[inline]
unsafe fn swab_bytes_with<T>(ptr: *mut T, elem_bytes: usize, count: TmsizeT, f: fn(&mut [u8])) {
    if ptr.is_null() || count <= 0 {
        return;
    }
    let Some(total) = (count as usize)
        .checked_mul(elem_bytes)
        .filter(|&n| n <= isize::MAX as usize)
    else {
        return;
    };
    // SAFETY: Caller guarantees `ptr` is valid for `count * elem_bytes` (`<= isize::MAX`) writable bytes;
    // operating on `u8` avoids any alignment assumptions on `ptr`.
    let bytes = unsafe { std::slice::from_raw_parts_mut(ptr as *mut u8, total) };
    f(bytes);
}

/// C ABI `TIFFSwabShort`: swaps bytes of a 16-bit integer in place.
///
/// # Safety
///
/// Non-null `wp` must point to at least 2 writable bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSwabShort(wp: *mut u16) {
    ffi_guard_void(|| {
        // SAFETY: Single 2-byte scalar forwarded to unaligned byte swapper.
        unsafe { swab_bytes_with(wp, 2, 1, swab_16bit_data) };
    });
}

/// C ABI `TIFFSwabLong`: swaps bytes of a 32-bit integer in place.
///
/// # Safety
///
/// Non-null `lp` must point to at least 4 writable bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSwabLong(lp: *mut u32) {
    ffi_guard_void(|| {
        // SAFETY: Single 4-byte scalar forwarded to unaligned byte swapper.
        unsafe { swab_bytes_with(lp, 4, 1, swab_32bit_data) };
    });
}

/// C ABI `TIFFSwabLong8`: swaps bytes of a 64-bit integer in place.
///
/// # Safety
///
/// Non-null `lp` must point to at least 8 writable bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSwabLong8(lp: *mut u64) {
    ffi_guard_void(|| {
        // SAFETY: Single 8-byte scalar forwarded to unaligned byte swapper.
        unsafe { swab_bytes_with(lp, 8, 1, swab_64bit_data) };
    });
}

/// C ABI `TIFFSwabFloat`: swaps bytes of a 32-bit float in place.
///
/// # Safety
///
/// Non-null `fp` must point to at least 4 writable bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSwabFloat(fp: *mut f32) {
    ffi_guard_void(|| {
        // SAFETY: Single 4-byte scalar forwarded to unaligned byte swapper.
        unsafe { swab_bytes_with(fp, 4, 1, swab_32bit_data) };
    });
}

/// C ABI `TIFFSwabDouble`: swaps bytes of a 64-bit double in place.
///
/// # Safety
///
/// Non-null `dp` must point to at least 8 writable bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSwabDouble(dp: *mut f64) {
    ffi_guard_void(|| {
        // SAFETY: Single 8-byte scalar forwarded to unaligned byte swapper.
        unsafe { swab_bytes_with(dp, 8, 1, swab_64bit_data) };
    });
}

/// C ABI `TIFFSwabArrayOfShort`: swaps bytes of `n` 16-bit elements in place.
///
/// # Safety
///
/// Non-null `wp` with `n > 0` must point to at least `n * 2` writable bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSwabArrayOfShort(wp: *mut u16, n: TmsizeT) {
    ffi_guard_void(|| {
        // SAFETY: `wp` covers `n * 2` writable bytes per C caller contract.
        unsafe { swab_bytes_with(wp, 2, n, swab_16bit_data) };
    });
}

/// C ABI `TIFFSwabArrayOfTriples`: swaps bytes 0 and 2 of `n` contiguous 3-byte triples.
///
/// # Safety
///
/// Non-null `tp` with `n > 0` must point to at least `n * 3` writable bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSwabArrayOfTriples(tp: *mut u8, n: TmsizeT) {
    ffi_guard_void(|| {
        // SAFETY: `tp` covers `n * 3` writable bytes per C caller contract.
        unsafe { swab_bytes_with(tp, 3, n, swab_array_of_triples) };
    });
}

/// C ABI `TIFFSwabArrayOfLong`: swaps bytes of `n` 32-bit elements in place.
///
/// # Safety
///
/// Non-null `lp` with `n > 0` must point to at least `n * 4` writable bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSwabArrayOfLong(lp: *mut u32, n: TmsizeT) {
    ffi_guard_void(|| {
        // SAFETY: `lp` covers `n * 4` writable bytes per C caller contract.
        unsafe { swab_bytes_with(lp, 4, n, swab_32bit_data) };
    });
}

/// C ABI `TIFFSwabArrayOfLong8`: swaps bytes of `n` 64-bit elements in place.
///
/// # Safety
///
/// Non-null `lp` with `n > 0` must point to at least `n * 8` writable bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSwabArrayOfLong8(lp: *mut u64, n: TmsizeT) {
    ffi_guard_void(|| {
        // SAFETY: `lp` covers `n * 8` writable bytes per C caller contract.
        unsafe { swab_bytes_with(lp, 8, n, swab_64bit_data) };
    });
}

/// C ABI `TIFFSwabArrayOfFloat`: swaps bytes of `n` 32-bit floats in place.
///
/// # Safety
///
/// Non-null `fp` with `n > 0` must point to at least `n * 4` writable bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSwabArrayOfFloat(fp: *mut f32, n: TmsizeT) {
    ffi_guard_void(|| {
        // SAFETY: `fp` covers `n * 4` writable bytes per C caller contract.
        unsafe { swab_bytes_with(fp, 4, n, swab_32bit_data) };
    });
}

/// C ABI `TIFFSwabArrayOfDouble`: swaps bytes of `n` 64-bit doubles in place.
///
/// # Safety
///
/// Non-null `dp` with `n > 0` must point to at least `n * 8` writable bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSwabArrayOfDouble(dp: *mut f64, n: TmsizeT) {
    ffi_guard_void(|| {
        // SAFETY: `dp` covers `n * 8` writable bytes per C caller contract.
        unsafe { swab_bytes_with(dp, 8, n, swab_64bit_data) };
    });
}

/// C ABI `TIFFReverseBits`: reverses the bit order within each of `n` bytes at `cp`.
///
/// # Safety
///
/// Non-null `cp` with `n > 0` must point to at least `n` writable bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFReverseBits(cp: *mut u8, n: TmsizeT) {
    ffi_guard_void(|| {
        // SAFETY: `cp` covers `n` writable bytes per C caller contract.
        unsafe { swab_bytes_with(cp, 1, n, reverse_bits) };
    });
}

/// C ABI `TIFFGetBitRevTable`: returns pointer to a static 256-byte bit-reversal (if non-zero)
/// or identity table (if `0`).
#[no_mangle]
pub extern "C-unwind" fn TIFFGetBitRevTable(reversed: c_int) -> *const c_uchar {
    ffi_guard_const_ptr(|| get_bit_rev_table(reversed != 0).as_ptr() as *const c_uchar)
}
