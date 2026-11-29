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

use std::ffi::{c_char, c_int, c_void};
use std::ptr::null_mut;

use crate::handle::TiffHandle;

use super::*;

unsafe extern "C-unwind" fn dummy_extr(
    _tif: *mut TiffHandle,
    _ud: *mut c_void,
    _module: *const c_char,
    _fmt: *const c_char,
    _ap: *mut c_void,
) -> c_int {
    1
}

#[test]
fn test_open_options_alloc_setters_and_null_safety() {
    // SAFETY: Tests allocate, mutate, verify, and free `CTiffOpenOptions` exclusively in-thread.
    unsafe {
        let opts = TIFFOpenOptionsAlloc();
        assert!(!opts.is_null());
        assert_eq!((*opts).max_single_mem_alloc, 0);
        assert_eq!((*opts).max_cumulated_mem_alloc, 0);
        assert_eq!((*opts).warn_about_unknown_tags, 0);
        assert!((*opts).errorhandler.is_none());
        assert!((*opts).warnhandler.is_none());

        let ud_err = 0x1111 as *mut c_void;
        let ud_warn = 0x2222 as *mut c_void;
        TIFFOpenOptionsSetMaxSingleMemAlloc(opts, 16384);
        TIFFOpenOptionsSetMaxCumulatedMemAlloc(opts, 65536);
        TIFFOpenOptionsSetWarnAboutUnknownTags(opts, 1);
        TIFFOpenOptionsSetErrorHandlerExtR(opts, Some(dummy_extr), ud_err);
        TIFFOpenOptionsSetWarningHandlerExtR(opts, Some(dummy_extr), ud_warn);

        assert_eq!((*opts).max_single_mem_alloc, 16384);
        assert_eq!((*opts).max_cumulated_mem_alloc, 65536);
        assert_eq!((*opts).warn_about_unknown_tags, 1);
        assert!((*opts).errorhandler.is_some());
        assert_eq!((*opts).errorhandler_user_data, ud_err);
        assert!((*opts).warnhandler.is_some());
        assert_eq!((*opts).warnhandler_user_data, ud_warn);

        TIFFOpenOptionsFree(opts);

        // Null pointers must be handled safely without UB.
        TIFFOpenOptionsSetMaxSingleMemAlloc(null_mut(), 10);
        TIFFOpenOptionsSetMaxCumulatedMemAlloc(null_mut(), 10);
        TIFFOpenOptionsSetWarnAboutUnknownTags(null_mut(), 1);
        TIFFOpenOptionsSetErrorHandlerExtR(null_mut(), Some(dummy_extr), null_mut());
        TIFFOpenOptionsSetWarningHandlerExtR(null_mut(), Some(dummy_extr), null_mut());
        TIFFOpenOptionsFree(null_mut());
    }
}
