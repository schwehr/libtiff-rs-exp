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

use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr::{null, null_mut};
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use crate::DIAG_HANDLER_TEST_LOCK;
use crate::handle::{ClientProcs, HandleOpenOpts, TiffHandle};

use super::*;

unsafe extern "C-unwind" fn capture_alloc_err(
    _tif: *mut TiffHandle,
    ud: *mut c_void,
    module: *const c_char,
    fmt: *const c_char,
    ap: *mut c_void,
) -> c_int {
    unsafe extern "C" {
        fn vsnprintf(s: *mut c_char, n: usize, format: *const c_char, arg: *mut c_void) -> c_int;
    }
    // SAFETY: `ud` points to live `Vec<String>` owned by the enclosing test.
    let log = unsafe { &mut *(ud as *mut Vec<String>) };
    let mut buf = [0_u8; 512];
    // SAFETY: `buf` is valid for 512 writable bytes and `fmt`/`ap` come from C varargs shim.
    let _ = unsafe { vsnprintf(buf.as_mut_ptr() as *mut c_char, buf.len(), fmt, ap) };
    let mod_s = if module.is_null() {
        ""
    } else {
        // SAFETY: Non-null `module` is a valid C string.
        unsafe { CStr::from_ptr(module) }.to_str().unwrap_or("")
    };
    // SAFETY: `vsnprintf` guarantees NUL termination within `buf`.
    let msg_s = unsafe { CStr::from_ptr(buf.as_ptr() as *const c_char) }
        .to_str()
        .unwrap_or("");
    log.push(format!("{mod_s}:{msg_s}"));
    1
}

#[test]
fn test_raw_alloc_and_buffer_ops() {
    // SAFETY: Allocations come from `_TIFFmalloc`/`_TIFFcalloc` and are freed via `_TIFFrealloc`/`_TIFFfree`.
    unsafe {
        assert!(_TIFFmalloc(0).is_null());
        assert!(_TIFFmalloc(-10).is_null());
        let p = _TIFFmalloc(16);
        assert!(!p.is_null());
        _TIFFmemset(p, 0xAB, 16);
        assert_eq!(std::slice::from_raw_parts(p as *const u8, 16), &[0xAB; 16]);

        assert!(_TIFFcalloc(0, 8).is_null());
        assert!(_TIFFcalloc(8, 0).is_null());
        assert!(_TIFFcalloc(-1, 8).is_null());
        let cz = _TIFFcalloc(4, 4);
        assert!(!cz.is_null());
        assert_eq!(std::slice::from_raw_parts(cz as *const u8, 16), &[0_u8; 16]);

        assert_eq!(_TIFFmemcmp(null(), cz, 4), 0);
        assert_eq!(_TIFFmemcmp(cz, cz, 4), 0);
        assert_eq!(_TIFFmemcmp(cz, p, 0), 0);
        assert!(_TIFFmemcmp(cz, p, 4) < 0);
        assert!(_TIFFmemcmp(p, cz, 4) > 0);
        _TIFFmemcpy(cz, p, 16);
        assert_eq!(_TIFFmemcmp(cz, p, 16), 0);
        _TIFFmemcpy(null_mut(), p, 4);
        _TIFFmemcpy(cz, cz, 4);
        _TIFFmemset(null_mut(), 1, 4);

        let grown = _TIFFrealloc(p, 32);
        assert!(!grown.is_null());
        // `_TIFFrealloc` must preserve original `[0xAB; 16]` prefix bytes after growing.
        assert_eq!(std::slice::from_raw_parts(grown as *const u8, 16), &[0xAB; 16]);
        assert!(_TIFFrealloc(grown, -1).is_null());
        assert!(_TIFFrealloc(grown, 0).is_null());
        _TIFFfree(cz);
        _TIFFfree(null_mut());
    }
}

#[test]
fn test_checked_alloc_and_checked_math_ffi() {
    let _lock = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut errors: Vec<String> = Vec::new();
    let opts = HandleOpenOpts {
        max_single_mem_alloc: 64,
        errorhandler: Some(capture_alloc_err),
        errorhandler_user_data: &raw mut errors as usize,
        ..HandleOpenOpts::default()
    };
    let tif = Box::into_raw(Box::new(TiffHandle::new(
        "mem.tif",
        0,
        -1,
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
        ClientProcs::default(),
        opts,
        None,
    )));
    // SAFETY: `tif` was just allocated via `Box::into_raw` and is freed via `Box::from_raw` at end.
    unsafe {
        (*tif).bind_self_ptr(tif);
        let m = _TIFFCheckMalloc(tif, 4, 8, c"strip_buf".as_ptr());
        assert!(!m.is_null());
        _TIFFmemset(m, 0x5C, 32);
        // Oversized `_TIFFCheckRealloc` returns NULL without freeing `m`, preserving original bytes.
        assert!(_TIFFCheckRealloc(tif, m, 9, 8, c"strip_buf".as_ptr()).is_null());
        assert_eq!(std::slice::from_raw_parts(m as *const u8, 32), &[0x5C; 32]);
        let r = _TIFFCheckRealloc(tif, m, 8, 8, c"strip_buf".as_ptr());
        assert!(!r.is_null());
        assert_eq!(std::slice::from_raw_parts(r as *const u8, 32), &[0x5C; 32]);
        _TIFFfree(r);

        // Single-alloc limit triggers both single-alloc diagnostic and Failed to allocate diagnostic.
        assert!(_TIFFCheckMalloc(tif, 10, 8, c"too_big".as_ptr()).is_null());
        assert!(errors.iter().any(|e| e.contains("beyond the 64 byte limit")));
        assert!(errors.iter().any(|e| e.contains("Failed to allocate memory for too_big")));

        // Null tif and null what fallback (silence global handler temporarily to keep test output clean).
        errors.clear();
        let prev_glob = crate::error_ffi::TIFFSetErrorHandler(None);
        assert!(_TIFFCheckMalloc(null_mut(), -1, 4, null()).is_null());
        let _ = crate::error_ffi::TIFFSetErrorHandler(prev_glob);

        // Checked math happy paths & overflow / invalid argument paths.
        assert_eq!(_TIFFMultiply32(tif, 6, 7, c"mul32".as_ptr()), 42);
        assert_eq!(_TIFFMultiply32(tif, u32::MAX, 2, c"mul32".as_ptr()), 0);
        assert_eq!(_TIFFMultiply32(null_mut(), u32::MAX, 2, null()), 0);

        assert_eq!(_TIFFMultiply64(tif, 6, 7, c"mul64".as_ptr()), 42);
        assert_eq!(_TIFFMultiply64(tif, u64::MAX, 2, c"mul64".as_ptr()), 0);

        assert_eq!(_TIFFAdd64(tif, 10, 20, c"add64".as_ptr()), 30);
        assert_eq!(_TIFFAdd64(tif, u64::MAX, 1, c"add64".as_ptr()), 0);
        assert_eq!(_TIFFAdd64(null_mut(), u64::MAX, 1, c"add64".as_ptr()), 0);

        assert_eq!(_TIFFMultiplySSize(tif, 5, 9, c"muls".as_ptr()), 45);
        assert_eq!(_TIFFMultiplySSize(tif, 0, 9, c"muls".as_ptr()), 0);
        assert_eq!(_TIFFMultiplySSize(tif, isize::MAX, 2, c"muls".as_ptr()), 0);

        assert_eq!(_TIFFAddSSize(tif, 5, 9, c"adds".as_ptr()), 14);
        assert_eq!(_TIFFAddSSize(tif, -1, 9, c"adds".as_ptr()), 0);
        assert_eq!(_TIFFAddSSize(tif, isize::MAX, 1, c"adds".as_ptr()), 0);

        assert_eq!(_TIFFCastUInt64ToSSize(tif, 1024, c"c64s".as_ptr()), 1024);
        assert_eq!(_TIFFCastUInt64ToSSize(tif, u64::MAX, c"c64s".as_ptr()), 0);

        assert_eq!(_TIFFCastUInt64ToUInt32(tif, 123, c"c64u32".as_ptr()), 123);
        assert_eq!(
            _TIFFCastUInt64ToUInt32(tif, u64::from(u32::MAX) + 1, c"c64u32".as_ptr()),
            0
        );

        assert_eq!(_TIFFComputeRowOffset(tif, 100, 0, c"rowoff".as_ptr()), 0);
        assert_eq!(_TIFFComputeRowOffset(tif, 100, 5, c"rowoff".as_ptr()), 500);
        assert_eq!(_TIFFComputeRowOffset(tif, -1, 5, c"rowoff".as_ptr()), 0);

        assert_eq!(_TIFFComputeBitOffset(tif, 10, 3, 8, c"bitoff".as_ptr()), 240);
        assert_eq!(_TIFFComputeBitOffset(tif, 5, 3, 12, c"bitoff12".as_ptr()), 180);
        assert_eq!(_TIFFComputeRowSize64(tif, 10, 3, 8, c"rowsize".as_ptr()), 30);
        assert_eq!(_TIFFComputeRowSize64(tif, 3, 3, 12, c"rowsize12".as_ptr()), 14);
        assert_eq!(
            _TIFFComputeBitOffset(tif, u32::MAX, u16::MAX, 16, c"bitmax".as_ptr()),
            u64::from(u32::MAX) * u64::from(u16::MAX) * 16
        );
        assert_eq!(
            _TIFFComputeRowSize64(tif, u32::MAX, u16::MAX, 16, c"rowmax".as_ptr()),
            (u64::from(u32::MAX) * u64::from(u16::MAX) * 16).div_ceil(8)
        );

        assert_eq!(_TIFFClampDoubleToUInt32(-5.0), 0);
        assert_eq!(_TIFFClampDoubleToUInt32(f64::NAN), u32::MAX);
        assert_eq!(_TIFFClampDoubleToUInt32(1e12), u32::MAX);
        assert_eq!(_TIFFClampDoubleToUInt32(42.9), 42);

        assert!(!errors.is_empty());
        drop(Box::from_raw(tif));
    }
}
