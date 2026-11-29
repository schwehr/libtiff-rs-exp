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
use std::ffi::CStr;

#[test]
fn test_tiff_get_version() {
    // SAFETY: `TIFFGetVersion` returns a pointer to a static NUL-terminated string.
    let ver = unsafe { CStr::from_ptr(TIFFGetVersion()) }
        .to_str()
        .expect("valid UTF-8");
    let first_line = ver.lines().next().expect("line 1 present");
    assert_eq!(first_line, "LIBTIFF, Version 4.7.2");
    assert_eq!(
        ver,
        "LIBTIFF, Version 4.7.2\nCopyright (c) 1988-1996 Sam Leffler\nCopyright (c) 1991-1996 Silicon Graphics, Inc."
    );
}

#[test]
fn test_c_shims_ready() {
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(variadic_shim_ready());
    assert!(tiff_codecs::jpeg_bridge_ready());
    // SAFETY: Null client callbacks fail open cleanly under test lock.
    let handle = unsafe {
        TIFFClientOpen(
            c"mem".as_ptr(),
            c"r".as_ptr(),
            std::ptr::null_mut(),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
    };
    assert!(handle.is_null());
}
