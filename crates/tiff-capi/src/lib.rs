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

//! Drop-in C ABI implementation for `libtiff.so.6` / `libtiff.a`.

pub mod alloc_ffi;
pub mod color_ffi;
pub mod error_ffi;
pub mod handle;
pub mod options_ffi;
pub mod rgba_ffi;
pub mod swab_ffi;

use std::ffi::c_char;
use std::ptr::null_mut;

use handle::{
    TIFFCloseProc, TIFFMapFileProc, TIFFReadWriteProc, TIFFSeekProc, TIFFSizeProc,
    TIFFUnmapFileProc, ThandleT, TiffHandle,
};

#[cfg(test)]
pub(crate) static DIAG_HANDLER_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod lib_tests;

// Line 1 matches upstream TIFFLIB_VERSION_STR verbatim so strict version parsers
// (such as Pillow's `version.split("\n")[0].split("Version ")[1]`) parse `"4.7.2"`.
const VERSION_STR: &[u8] = b"LIBTIFF, Version 4.7.2\nCopyright (c) 1988-1996 Sam Leffler\nCopyright (c) 1991-1996 Silicon Graphics, Inc.\nImplementation: libtiff-rs\0";

/// C ABI `TIFFGetVersion`: returns static upstream-compatible version banner.
#[no_mangle]
pub extern "C" fn TIFFGetVersion() -> *const c_char {
    VERSION_STR.as_ptr() as *const c_char
}

/// Confirms linkage of the C variadic shim archive.
pub fn variadic_shim_ready() -> bool {
    extern "C" {
        fn libtiff_rs_variadic_shim_abi_marker() -> i32;
    }
    // SAFETY: Pure C marker function taking no pointers and returning an int.
    unsafe { libtiff_rs_variadic_shim_abi_marker() == 1 }
}

// Stage 6 Wave 6B replaces via io_ffi
///
/// # Safety
///
/// Placeholder C ABI entry point taking nullable C strings and callback pointers.
#[no_mangle]
pub unsafe extern "C" fn TIFFClientOpen(
    _name: *const c_char,
    _mode: *const c_char,
    _clientdata: ThandleT,
    _readproc: TIFFReadWriteProc,
    _writeproc: TIFFReadWriteProc,
    _seekproc: TIFFSeekProc,
    _closeproc: TIFFCloseProc,
    _sizeproc: TIFFSizeProc,
    _mapproc: TIFFMapFileProc,
    _unmapproc: TIFFUnmapFileProc,
) -> *mut TiffHandle {
    null_mut()
}
