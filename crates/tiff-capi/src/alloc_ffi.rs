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

//! LibTIFF C ABI memory allocator, buffer manipulation, checked-allocation, and checked-math
//! functions (`tif_unix.c` & `tif_aux.c`).

use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr::null_mut;

use tiff_core::error::{DiagArg, Diagnostic, TiffError, FMT_ALLOC_FAILED_ELEMENTS};
use tiff_core::math::{
    add_64, add_ssize, cast_u64_to_ssize, cast_u64_to_u32, clamp_double_to_u32,
    compute_bit_offset, compute_row_offset, compute_row_size_64, multiply_32, multiply_64,
    multiply_ssize,
};

use crate::handle::{
    emit_diagnostic_for_handle, ffi_guard_int, ffi_guard_ptr, ffi_guard_val, ffi_guard_void,
    TiffHandle, TmsizeT,
};

#[cfg(test)]
#[path = "alloc_ffi_tests.rs"]
mod alloc_ffi_tests;

extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn calloc(nmemb: usize, size: usize) -> *mut c_void;
    fn realloc(ptr: *mut c_void, size: usize) -> *mut c_void;
    fn free(ptr: *mut c_void);
}

unsafe fn module_str_or_empty(module: *const c_char) -> String {
    if module.is_null() {
        return String::new();
    }
    // SAFETY: Caller guarantees non-null `module` is a NUL-terminated C string.
    unsafe { CStr::from_ptr(module) }
        .to_string_lossy()
        .into_owned()
}

unsafe fn emit_overflow_diag(
    tif: *mut TiffHandle,
    module: *const c_char,
    require_tif: bool,
    err: &TiffError,
) {
    if module.is_null() || (require_tif && tif.is_null()) {
        return;
    }
    let diag = err.to_diagnostic();
    // SAFETY: `tif` is either null (when `!require_tif`) or guaranteed valid by C caller.
    unsafe { emit_diagnostic_for_handle(tif, &diag) };
}

unsafe fn handle_module_name(tif: *mut TiffHandle) -> String {
    if tif.is_null() {
        return "libtiff".to_owned();
    }
    // SAFETY: Caller guarantees non-null `tif` points to a live `TiffHandle`.
    unsafe { CStr::from_ptr((&*tif).filename_ptr()) }
        .to_string_lossy()
        .into_owned()
}

/// C ABI `_TIFFmalloc`: allocates `s` bytes via libc `malloc`, returning null for `s <= 0`.
///
/// # Safety
///
/// Non-null returned pointers must be freed via `_TIFFfree` or resized via `_TIFFrealloc`.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFmalloc(s: TmsizeT) -> *mut c_void {
    ffi_guard_ptr(|| {
        if s <= 0 {
            return null_mut();
        }
        // SAFETY: `s > 0` fits in `usize`.
        unsafe { malloc(s as usize) }
    })
}

/// C ABI `_TIFFcalloc`: allocates zeroed `nmemb * siz` bytes via libc `calloc`.
///
/// # Safety
///
/// Non-null returned pointers must be freed via `_TIFFfree` or resized via `_TIFFrealloc`.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFcalloc(nmemb: TmsizeT, siz: TmsizeT) -> *mut c_void {
    ffi_guard_ptr(|| {
        if nmemb <= 0 || siz <= 0 {
            return null_mut();
        }
        // SAFETY: Positive signed sizes fit in `usize`; libc `calloc` checks multiplication overflow.
        unsafe { calloc(nmemb as usize, siz as usize) }
    })
}

/// C ABI `_TIFFrealloc`: resizes an allocation previously returned by `_TIFFmalloc`/`_TIFFcalloc`.
///
/// # Safety
///
/// `p` must be null or previously returned by `_TIFFmalloc`/`_TIFFcalloc`/`_TIFFrealloc` and not yet freed.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFrealloc(p: *mut c_void, s: TmsizeT) -> *mut c_void {
    ffi_guard_ptr(|| {
        if s < 0 {
            return null_mut();
        }
        if s == 0 {
            // SAFETY: Freeing `p` (or no-op if null) matches C `realloc(p, 0)` without leak.
            unsafe { free(p) };
            return null_mut();
        }
        // SAFETY: `p` is null or came from libc allocator and `s > 0` fits `usize`.
        unsafe { realloc(p, s as usize) }
    })
}

/// C ABI `_TIFFfree`: frees memory allocated by `_TIFFmalloc`, `_TIFFcalloc`, or `_TIFFrealloc`.
///
/// # Safety
///
/// `p` must be null or a live allocation returned by `_TIFF*alloc` and not previously freed.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFfree(p: *mut c_void) {
    ffi_guard_void(|| {
        // SAFETY: Caller guarantees `p` is null or allocated by libc allocator.
        unsafe { free(p) };
    });
}

/// C ABI `_TIFFmemset`: fills `c` bytes starting at `p` with byte `(v as u8)`.
///
/// # Safety
///
/// When `p` is non-null and `c > 0`, `[p, p + c)` must be valid writable memory.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFmemset(p: *mut c_void, v: c_int, c: TmsizeT) {
    ffi_guard_void(|| {
        if p.is_null() || c <= 0 {
            return;
        }
        // SAFETY: Caller guarantees `[p, p + c)` is valid writable memory.
        unsafe { std::ptr::write_bytes(p as *mut u8, v as u8, c as usize) };
    });
}

/// C ABI `_TIFFmemcpy`: copies `c` bytes from `s` into `d` safely even if pointers alias.
///
/// # Safety
///
/// When `d` and `s` are non-null and `c > 0`, `[s, s + c)` must be readable and `[d, d + c)` writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFmemcpy(d: *mut c_void, s: *const c_void, c: TmsizeT) {
    ffi_guard_void(|| {
        if d.is_null() || s.is_null() || c <= 0 || std::ptr::eq(d, s) {
            return;
        }
        // SAFETY: `std::ptr::copy` permits overlap and caller guarantees `c` valid bytes at `s`/`d`.
        unsafe { std::ptr::copy(s as *const u8, d as *mut u8, c as usize) };
    });
}

/// C ABI `_TIFFmemcmp`: lexicographically compares `c` bytes of `p1` and `p2`.
///
/// # Safety
///
/// When `p1` and `p2` are non-null and `c > 0`, both must point to at least `c` readable bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFmemcmp(
    p1: *const c_void,
    p2: *const c_void,
    c: TmsizeT,
) -> c_int {
    ffi_guard_int(|| {
        if c <= 0 || p1.is_null() || p2.is_null() || std::ptr::eq(p1, p2) {
            return 0;
        }
        let n = c as usize;
        // SAFETY: Caller guarantees `p1` and `p2` are readable for `n` bytes.
        let (a, b) = unsafe {
            (
                std::slice::from_raw_parts(p1 as *const u8, n),
                std::slice::from_raw_parts(p2 as *const u8, n),
            )
        };
        for (&lhs, &rhs) in a.iter().zip(b.iter()) {
            if lhs != rhs {
                return c_int::from(lhs) - c_int::from(rhs);
            }
        }
        0
    })
}

/// C ABI `_TIFFCheckRealloc`: checked resize with `max_single_mem_alloc` enforcement and
/// `TIFFErrorExtR` failure reporting.
///
/// # Safety
///
/// Non-null `tif` must be a valid [`TiffHandle`], `buffer` must be null or a live `_TIFF*alloc`
/// pointer, and non-null `what` must be a valid NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFCheckRealloc(
    tif: *mut TiffHandle,
    buffer: *mut c_void,
    nmemb: TmsizeT,
    elem_size: TmsizeT,
    what: *const c_char,
) -> *mut c_void {
    let mut pending_limit: Option<Diagnostic> = None;
    let mut pending_fail: Option<Diagnostic> = None;
    let cp = ffi_guard_ptr(|| {
        let mut cp = null_mut();
        if let Ok(total) = multiply_ssize(nmemb, elem_size, "alloc") {
            let total_usize = total as usize;
            let single_limit = if !tif.is_null() {
                // SAFETY: Caller guarantees valid `tif` handle when non-null.
                unsafe { (&*tif).open_opts.get().max_single_mem_alloc }
            } else {
                0
            };
            if single_limit > 0 && total_usize > single_limit {
                // SAFETY: `single_limit > 0` implies `tif` is non-null.
                let tif_mod = unsafe { handle_module_name(tif) };
                pending_limit = Some(
                    TiffError::single_alloc_limit(tif_mod, total_usize, single_limit)
                        .to_diagnostic(),
                );
            } else {
                // SAFETY: `total > 0`; `buffer` is null or libc-allocated.
                cp = unsafe { realloc(buffer, total_usize) };
            }
        }

        if cp.is_null() {
            // SAFETY: Caller guarantees valid `tif` handle when non-null.
            let tif_mod = unsafe { handle_module_name(tif) };
            let what_str = if what.is_null() {
                "<unknown>".to_owned()
            } else {
                // SAFETY: Non-null `what` is a valid C string.
                unsafe { CStr::from_ptr(what) }
                    .to_string_lossy()
                    .into_owned()
            };
            pending_fail = Some(Diagnostic::error(
                tif_mod,
                FMT_ALLOC_FAILED_ELEMENTS,
                vec![
                    DiagArg::Str(what_str),
                    DiagArg::I64(nmemb as i64),
                    DiagArg::I64(elem_size as i64),
                ],
            ));
        }
        cp
    });
    if let Some(diag) = pending_limit {
        // SAFETY: Dispatched outside `catch_unwind` so throwing C++ handlers unwind cleanly.
        unsafe { emit_diagnostic_for_handle(tif, &diag) };
    }
    if let Some(diag) = pending_fail {
        // SAFETY: Dispatched outside `catch_unwind` so throwing C++ handlers unwind cleanly.
        unsafe { emit_diagnostic_for_handle(tif, &diag) };
    }
    cp
}

/// C ABI `_TIFFCheckMalloc`: checked allocation equivalent to `_TIFFCheckRealloc(tif, NULL, ...)`.
///
/// # Safety
///
/// Non-null `tif` must be a valid [`TiffHandle`], and non-null `what` must be a NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFCheckMalloc(
    tif: *mut TiffHandle,
    nmemb: TmsizeT,
    elem_size: TmsizeT,
    what: *const c_char,
) -> *mut c_void {
    // SAFETY: Forwards arguments verbatim to `_TIFFCheckRealloc` with `buffer = NULL`.
    unsafe { _TIFFCheckRealloc(tif, null_mut(), nmemb, elem_size, what) }
}

/// C ABI `_TIFFMultiply32`: checked `uint32_t` product returning `0` and logging on overflow.
///
/// # Safety
///
/// Non-null `tif` must be a valid [`TiffHandle`] and non-null `module` a valid NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFMultiply32(
    tif: *mut TiffHandle,
    first: u32,
    second: u32,
    module: *const c_char,
) -> u32 {
    ffi_guard_val(0, || {
        // SAFETY: Caller guarantees valid `module` C string when non-null.
        let mod_str = unsafe { module_str_or_empty(module) };
        match multiply_32(first, second, &mod_str) {
            Ok(v) => v,
            Err(err) => {
                // SAFETY: Caller guarantees `tif` and `module` validity when non-null.
                unsafe { emit_overflow_diag(tif, module, false, &err) };
                0
            }
        }
    })
}

/// C ABI `_TIFFMultiply64`: checked `uint64_t` product returning `0` and logging on overflow.
///
/// # Safety
///
/// Non-null `tif` must be a valid [`TiffHandle`] and non-null `module` a valid NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFMultiply64(
    tif: *mut TiffHandle,
    first: u64,
    second: u64,
    module: *const c_char,
) -> u64 {
    ffi_guard_val(0, || {
        // SAFETY: Caller guarantees valid `module` C string when non-null.
        let mod_str = unsafe { module_str_or_empty(module) };
        match multiply_64(first, second, &mod_str) {
            Ok(v) => v,
            Err(err) => {
                // SAFETY: Caller guarantees `tif` and `module` validity when non-null.
                unsafe { emit_overflow_diag(tif, module, false, &err) };
                0
            }
        }
    })
}

/// C ABI `_TIFFAdd64`: checked `uint64_t` sum returning `0` and logging on overflow.
///
/// # Safety
///
/// Non-null `tif` must be a valid [`TiffHandle`] and non-null `module` a valid NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFAdd64(
    tif: *mut TiffHandle,
    first: u64,
    second: u64,
    module: *const c_char,
) -> u64 {
    ffi_guard_val(0, || {
        // SAFETY: Caller guarantees valid `module` C string when non-null.
        let mod_str = unsafe { module_str_or_empty(module) };
        match add_64(first, second, &mod_str) {
            Ok(v) => v,
            Err(err) => {
                // SAFETY: Caller guarantees `tif` and `module` validity when non-null.
                unsafe { emit_overflow_diag(tif, module, true, &err) };
                0
            }
        }
    })
}

/// C ABI `_TIFFMultiplySSize`: checked strictly-positive `tmsize_t` product returning `0` on error.
///
/// # Safety
///
/// Non-null `tif` must be a valid [`TiffHandle`] and non-null `module` a valid NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFMultiplySSize(
    tif: *mut TiffHandle,
    first: TmsizeT,
    second: TmsizeT,
    module: *const c_char,
) -> TmsizeT {
    ffi_guard_val(0, || {
        // SAFETY: Caller guarantees valid `module` C string when non-null.
        let mod_str = unsafe { module_str_or_empty(module) };
        match multiply_ssize(first, second, &mod_str) {
            Ok(v) => v,
            Err(err) => {
                // SAFETY: Caller guarantees `tif` and `module` validity when non-null.
                unsafe { emit_overflow_diag(tif, module, true, &err) };
                0
            }
        }
    })
}

/// C ABI `_TIFFAddSSize`: checked non-negative `tmsize_t` sum returning `0` on error.
///
/// # Safety
///
/// Non-null `tif` must be a valid [`TiffHandle`] and non-null `module` a valid NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFAddSSize(
    tif: *mut TiffHandle,
    first: TmsizeT,
    second: TmsizeT,
    module: *const c_char,
) -> TmsizeT {
    ffi_guard_val(0, || {
        // SAFETY: Caller guarantees valid `module` C string when non-null.
        let mod_str = unsafe { module_str_or_empty(module) };
        match add_ssize(first, second, &mod_str) {
            Ok(v) => v,
            Err(err) => {
                // SAFETY: Caller guarantees `tif` and `module` validity when non-null.
                unsafe { emit_overflow_diag(tif, module, true, &err) };
                0
            }
        }
    })
}

/// C ABI `_TIFFCastUInt64ToSSize`: checked cast from `uint64_t` to `tmsize_t`.
///
/// # Safety
///
/// Non-null `tif` must be a valid [`TiffHandle`] and non-null `module` a valid NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFCastUInt64ToSSize(
    tif: *mut TiffHandle,
    val: u64,
    module: *const c_char,
) -> TmsizeT {
    ffi_guard_val(0, || {
        // SAFETY: Caller guarantees valid `module` C string when non-null.
        let mod_str = unsafe { module_str_or_empty(module) };
        match cast_u64_to_ssize(val, &mod_str) {
            Ok(v) => v,
            Err(err) => {
                // SAFETY: Caller guarantees `tif` and `module` validity when non-null.
                unsafe { emit_overflow_diag(tif, module, true, &err) };
                0
            }
        }
    })
}

/// C ABI `_TIFFCastUInt64ToUInt32`: checked cast from `uint64_t` to `uint32_t`.
///
/// # Safety
///
/// Non-null `tif` must be a valid [`TiffHandle`] and non-null `module` a valid NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFCastUInt64ToUInt32(
    tif: *mut TiffHandle,
    val: u64,
    module: *const c_char,
) -> u32 {
    ffi_guard_val(0, || {
        // SAFETY: Caller guarantees valid `module` C string when non-null.
        let mod_str = unsafe { module_str_or_empty(module) };
        match cast_u64_to_u32(val, &mod_str) {
            Ok(v) => v,
            Err(err) => {
                // SAFETY: Caller guarantees `tif` and `module` validity when non-null.
                unsafe { emit_overflow_diag(tif, module, true, &err) };
                0
            }
        }
    })
}

/// C ABI `_TIFFComputeRowOffset`: computes `row_size * row` via checked `tmsize_t` multiply.
///
/// # Safety
///
/// Non-null `tif` must be a valid [`TiffHandle`] and non-null `module` a valid NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFComputeRowOffset(
    tif: *mut TiffHandle,
    row_size: TmsizeT,
    row: u32,
    module: *const c_char,
) -> TmsizeT {
    ffi_guard_val(0, || {
        // SAFETY: Caller guarantees valid `module` C string when non-null.
        let mod_str = unsafe { module_str_or_empty(module) };
        match compute_row_offset(row_size, row, &mod_str) {
            Ok(v) => v,
            Err(err) => {
                // SAFETY: Caller guarantees `tif` and `module` validity when non-null.
                unsafe { emit_overflow_diag(tif, module, true, &err) };
                0
            }
        }
    })
}

/// C ABI `_TIFFComputeBitOffset`: computes `pixel * spp * bps` as `uint64_t`.
///
/// # Safety
///
/// Non-null `tif`/`_module` pointers, if provided, are unused and not dereferenced.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFComputeBitOffset(
    _tif: *mut TiffHandle,
    pixel: u32,
    spp: u16,
    bps: u16,
    _module: *const c_char,
) -> u64 {
    ffi_guard_val(0, || compute_bit_offset(pixel, spp, bps))
}

/// C ABI `_TIFFComputeRowSize64`: computes `ceil(width * spp * bps / 8)` as `uint64_t`.
///
/// # Safety
///
/// Non-null `tif`/`_module` pointers, if provided, are unused and not dereferenced.
#[no_mangle]
pub unsafe extern "C-unwind" fn _TIFFComputeRowSize64(
    _tif: *mut TiffHandle,
    width: u32,
    spp: u16,
    bps: u16,
    _module: *const c_char,
) -> u64 {
    ffi_guard_val(0, || compute_row_size_64(width, spp, bps))
}

/// C ABI `_TIFFClampDoubleToUInt32`: clamps `double` to `[0, UINT32_MAX]` matching upstream 4.7.2.
#[no_mangle]
pub extern "C-unwind" fn _TIFFClampDoubleToUInt32(val: f64) -> u32 {
    ffi_guard_val(u32::MAX, || clamp_double_to_u32(val))
}
