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

//! Global error and warning handler registries (`TIFFSet*Handler*`) and C bridge accessors
//! consumed by `c_shim/variadic_shim.c`.

use std::ffi::{c_char, c_int, c_void};
use std::mem::transmute;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::Once;

use crate::handle::{
    ffi_guard_val, ffi_guard_void, TIFFErrorHandler, TIFFErrorHandlerExt, TIFFErrorHandlerExtR,
    ThandleT, TiffHandle,
};

#[cfg(test)]
#[path = "error_ffi_tests.rs"]
mod error_ffi_tests;

extern "C-unwind" {
    fn libtiff_rs_default_error_handler(module: *const c_char, fmt: *const c_char, ap: *mut c_void);
    fn libtiff_rs_default_warning_handler(
        module: *const c_char,
        fmt: *const c_char,
        ap: *mut c_void,
    );
}

static INIT_DEFAULTS: Once = Once::new();
static GLOBAL_ERROR_HANDLER: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static GLOBAL_ERROR_HANDLER_EXT: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static GLOBAL_WARNING_HANDLER: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static GLOBAL_WARNING_HANDLER_EXT: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

fn ensure_defaults_initialized() {
    INIT_DEFAULTS.call_once(|| {
        let err_ptr = libtiff_rs_default_error_handler as *const () as *mut c_void;
        let warn_ptr = libtiff_rs_default_warning_handler as *const () as *mut c_void;
        GLOBAL_ERROR_HANDLER.store(err_ptr, Ordering::Release);
        GLOBAL_WARNING_HANDLER.store(warn_ptr, Ordering::Release);
    });
}

#[inline]
unsafe fn ptr_to_opt_fn<F: Copy>(ptr: *mut c_void) -> Option<F> {
    if ptr.is_null() {
        None
    } else {
        // SAFETY: `ptr` was stored from a matching `Option<F>` function pointer of identical size.
        Some(unsafe { std::mem::transmute_copy(&ptr) })
    }
}

#[inline]
fn opt_fn_to_ptr<F>(opt: Option<F>) -> *mut c_void {
    match opt {
        None => null_mut(),
        Some(f) => {
            const { assert!(size_of::<F>() == size_of::<*mut c_void>()) };
            // SAFETY: Function pointer `F` has pointer size and representation in C ABI.
            unsafe { *(&f as *const F as *const *mut c_void) }
        }
    }
}

/// C ABI `TIFFSetErrorHandler`: sets the global error handler and returns the previous one.
///
/// # Safety
///
/// If `handler` is `Some`, it must remain valid for the duration it is installed globally.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSetErrorHandler(handler: TIFFErrorHandler) -> TIFFErrorHandler {
    ffi_guard_val(None, || {
        ensure_defaults_initialized();
        let prev = GLOBAL_ERROR_HANDLER.swap(opt_fn_to_ptr(handler), Ordering::AcqRel);
        // SAFETY: Pointer came from `TIFFErrorHandler` slot.
        unsafe { ptr_to_opt_fn(prev) }
    })
}

/// C ABI `TIFFSetErrorHandlerExt`: sets the global extended error handler (`thandle_t`).
///
/// # Safety
///
/// If `handler` is `Some`, it must remain valid for the duration it is installed globally.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSetErrorHandlerExt(
    handler: TIFFErrorHandlerExt,
) -> TIFFErrorHandlerExt {
    ffi_guard_val(None, || {
        ensure_defaults_initialized();
        let prev = GLOBAL_ERROR_HANDLER_EXT.swap(opt_fn_to_ptr(handler), Ordering::AcqRel);
        // SAFETY: Pointer came from `TIFFErrorHandlerExt` slot.
        unsafe { ptr_to_opt_fn(prev) }
    })
}

/// C ABI `TIFFSetWarningHandler`: sets the global warning handler and returns the previous one.
///
/// # Safety
///
/// If `handler` is `Some`, it must remain valid for the duration it is installed globally.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSetWarningHandler(handler: TIFFErrorHandler) -> TIFFErrorHandler {
    ffi_guard_val(None, || {
        ensure_defaults_initialized();
        let prev = GLOBAL_WARNING_HANDLER.swap(opt_fn_to_ptr(handler), Ordering::AcqRel);
        // SAFETY: Pointer came from `TIFFErrorHandler` slot.
        unsafe { ptr_to_opt_fn(prev) }
    })
}

/// C ABI `TIFFSetWarningHandlerExt`: sets the global extended warning handler (`thandle_t`).
///
/// # Safety
///
/// If `handler` is `Some`, it must remain valid for the duration it is installed globally.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSetWarningHandlerExt(
    handler: TIFFErrorHandlerExt,
) -> TIFFErrorHandlerExt {
    ffi_guard_val(None, || {
        ensure_defaults_initialized();
        let prev = GLOBAL_WARNING_HANDLER_EXT.swap(opt_fn_to_ptr(handler), Ordering::AcqRel);
        // SAFETY: Pointer came from `TIFFErrorHandlerExt` slot.
        unsafe { ptr_to_opt_fn(prev) }
    })
}

/// Internal C shim accessor returning the active global `TIFFErrorHandler`.
#[no_mangle]
pub extern "C-unwind" fn libtiff_rs_get_error_handler() -> TIFFErrorHandler {
    ffi_guard_val(None, || {
        ensure_defaults_initialized();
        let ptr = GLOBAL_ERROR_HANDLER.load(Ordering::Acquire);
        // SAFETY: `ptr` stores `Option<fn>` compatible with `TIFFErrorHandler`.
        unsafe { transmute::<*mut c_void, TIFFErrorHandler>(ptr) }
    })
}

/// Internal C shim accessor returning the active global `TIFFErrorHandlerExt`.
#[no_mangle]
pub extern "C-unwind" fn libtiff_rs_get_error_handler_ext() -> TIFFErrorHandlerExt {
    ffi_guard_val(None, || {
        ensure_defaults_initialized();
        let ptr = GLOBAL_ERROR_HANDLER_EXT.load(Ordering::Acquire);
        // SAFETY: `ptr` stores `Option<fn>` compatible with `TIFFErrorHandlerExt`.
        unsafe { ptr_to_opt_fn(ptr) }
    })
}

/// Internal C shim accessor returning the active global `TIFFWarningHandler`.
#[no_mangle]
pub extern "C-unwind" fn libtiff_rs_get_warning_handler() -> TIFFErrorHandler {
    ffi_guard_val(None, || {
        ensure_defaults_initialized();
        let ptr = GLOBAL_WARNING_HANDLER.load(Ordering::Acquire);
        // SAFETY: `ptr` stores `Option<fn>` compatible with `TIFFErrorHandler`.
        unsafe { ptr_to_opt_fn(ptr) }
    })
}

/// Internal C shim accessor returning the active global `TIFFWarningHandlerExt`.
#[no_mangle]
pub extern "C-unwind" fn libtiff_rs_get_warning_handler_ext() -> TIFFErrorHandlerExt {
    ffi_guard_val(None, || {
        ensure_defaults_initialized();
        let ptr = GLOBAL_WARNING_HANDLER_EXT.load(Ordering::Acquire);
        // SAFETY: `ptr` stores `Option<fn>` compatible with `TIFFErrorHandlerExt`.
        unsafe { ptr_to_opt_fn(ptr) }
    })
}

/// Internal C shim accessor extracting per-handle `ExtR` handler, user data, and `clientdata`
/// safely without coupling `variadic_shim.c` to Rust struct layout.
///
/// # Safety
///
/// If non-null, `tif`, `out_handler`, `out_user_data`, and `out_clientdata` must be valid.
#[no_mangle]
pub unsafe extern "C-unwind" fn libtiff_rs_handle_diag_extract(
    tif: *mut TiffHandle,
    is_error: c_int,
    out_handler: *mut TIFFErrorHandlerExtR,
    out_user_data: *mut *mut c_void,
    out_clientdata: *mut ThandleT,
) {
    ffi_guard_void(|| {
        if !out_handler.is_null() {
            // SAFETY: Caller guarantees non-null out pointer is writable.
            unsafe { *out_handler = None };
        }
        if !out_user_data.is_null() {
            // SAFETY: Caller guarantees non-null out pointer is writable.
            unsafe { *out_user_data = null_mut() };
        }
        if !out_clientdata.is_null() {
            // SAFETY: Caller guarantees non-null out pointer is writable.
            unsafe { *out_clientdata = null_mut() };
        }
        if tif.is_null() {
            return;
        }
        // SAFETY: `tif` checked non-null and guaranteed valid by caller.
        let handle = unsafe { &*tif };
        let opts = handle.open_opts.get();
        let (h, ud) = if is_error != 0 {
            (opts.errorhandler, opts.errorhandler_user_data as *mut c_void)
        } else {
            (opts.warnhandler, opts.warnhandler_user_data as *mut c_void)
        };
        if !out_handler.is_null() {
            // SAFETY: Valid writable out pointer.
            unsafe { *out_handler = h };
        }
        if !out_user_data.is_null() {
            // SAFETY: Valid writable out pointer.
            unsafe { *out_user_data = ud };
        }
        if !out_clientdata.is_null() {
            let cd = handle.clientdata.load(Ordering::Acquire) as ThandleT;
            // SAFETY: Valid writable out pointer.
            unsafe { *out_clientdata = cd };
        }
    });
}
