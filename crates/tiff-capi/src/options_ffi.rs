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

//! Open-time options allocator and setters (`TIFFOpenOptions*` added in LibTIFF 4.5..=4.7.1).

use std::ffi::{c_int, c_void};
use std::mem::size_of;

use crate::alloc_ffi::{_TIFFcalloc, _TIFFfree};
use crate::handle::{ffi_guard_ptr, ffi_guard_void, CTiffOpenOptions, TIFFErrorHandlerExtR, TmsizeT};

#[cfg(test)]
#[path = "options_ffi_tests.rs"]
mod options_ffi_tests;

/// C ABI `TIFFOpenOptionsAlloc`: allocates and zero-initializes a [`CTiffOpenOptions`] struct.
///
/// # Safety
///
/// Caller must eventually release the non-null returned pointer using `TIFFOpenOptionsFree`.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFOpenOptionsAlloc() -> *mut CTiffOpenOptions {
    ffi_guard_ptr(|| {
        // SAFETY: `size_of::<CTiffOpenOptions>()` fits `TmsizeT`; zeroed layout matches `Default`.
        unsafe { _TIFFcalloc(1, size_of::<CTiffOpenOptions>() as TmsizeT) as *mut CTiffOpenOptions }
    })
}

/// C ABI `TIFFOpenOptionsFree`: frees a [`CTiffOpenOptions`] struct allocated by `TIFFOpenOptionsAlloc`.
///
/// # Safety
///
/// `opts` must be null or previously returned by `TIFFOpenOptionsAlloc` and not yet freed.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFOpenOptionsFree(opts: *mut CTiffOpenOptions) {
    ffi_guard_void(|| {
        // SAFETY: Forwards nullable pointer to `_TIFFfree`.
        unsafe { _TIFFfree(opts as *mut c_void) };
    });
}

/// C ABI `TIFFOpenOptionsSetMaxSingleMemAlloc`: sets single-allocation ceiling (`0` = unlimited).
///
/// # Safety
///
/// If non-null, `opts` must point to a valid mutable [`CTiffOpenOptions`].
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFOpenOptionsSetMaxSingleMemAlloc(
    opts: *mut CTiffOpenOptions,
    max_single_mem_alloc: TmsizeT,
) {
    ffi_guard_void(|| {
        // SAFETY: Caller guarantees non-null `opts` points to valid writable `CTiffOpenOptions`.
        if let Some(o) = unsafe { opts.as_mut() } {
            o.max_single_mem_alloc = max_single_mem_alloc;
        }
    });
}

/// C ABI `TIFFOpenOptionsSetMaxCumulatedMemAlloc`: sets cumulative handle ceiling (`0` = unlimited).
///
/// # Safety
///
/// If non-null, `opts` must point to a valid mutable [`CTiffOpenOptions`].
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFOpenOptionsSetMaxCumulatedMemAlloc(
    opts: *mut CTiffOpenOptions,
    max_cumulated_mem_alloc: TmsizeT,
) {
    ffi_guard_void(|| {
        // SAFETY: Caller guarantees non-null `opts` points to valid writable `CTiffOpenOptions`.
        if let Some(o) = unsafe { opts.as_mut() } {
            o.max_cumulated_mem_alloc = max_cumulated_mem_alloc;
        }
    });
}

/// C ABI `TIFFOpenOptionsSetWarnAboutUnknownTags`: toggles unknown IFD tag warnings.
///
/// # Safety
///
/// If non-null, `opts` must point to a valid mutable [`CTiffOpenOptions`].
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFOpenOptionsSetWarnAboutUnknownTags(
    opts: *mut CTiffOpenOptions,
    warn_about_unknown_tags: c_int,
) {
    ffi_guard_void(|| {
        // SAFETY: Caller guarantees non-null `opts` points to valid writable `CTiffOpenOptions`.
        if let Some(o) = unsafe { opts.as_mut() } {
            o.warn_about_unknown_tags = warn_about_unknown_tags;
        }
    });
}

/// C ABI `TIFFOpenOptionsSetErrorHandlerExtR`: attaches per-handle error callback and user data.
///
/// # Safety
///
/// If non-null, `opts` must point to a valid mutable [`CTiffOpenOptions`] and callback pointers
/// must remain valid while attached.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFOpenOptionsSetErrorHandlerExtR(
    opts: *mut CTiffOpenOptions,
    handler: TIFFErrorHandlerExtR,
    errorhandler_user_data: *mut c_void,
) {
    ffi_guard_void(|| {
        // SAFETY: Caller guarantees non-null `opts` points to valid writable `CTiffOpenOptions`.
        if let Some(o) = unsafe { opts.as_mut() } {
            o.errorhandler = handler;
            o.errorhandler_user_data = errorhandler_user_data;
        }
    });
}

/// C ABI `TIFFOpenOptionsSetWarningHandlerExtR`: attaches per-handle warning callback and user data.
///
/// # Safety
///
/// If non-null, `opts` must point to a valid mutable [`CTiffOpenOptions`] and callback pointers
/// must remain valid while attached.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFOpenOptionsSetWarningHandlerExtR(
    opts: *mut CTiffOpenOptions,
    handler: TIFFErrorHandlerExtR,
    warnhandler_user_data: *mut c_void,
) {
    ffi_guard_void(|| {
        // SAFETY: Caller guarantees non-null `opts` points to valid writable `CTiffOpenOptions`.
        if let Some(o) = unsafe { opts.as_mut() } {
            o.warnhandler = handler;
            o.warnhandler_user_data = warnhandler_user_data;
        }
    });
}
