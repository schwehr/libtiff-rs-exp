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
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;

use crate::DIAG_HANDLER_TEST_LOCK;
use crate::handle::{ClientProcs, HandleOpenOpts, ThandleT, TiffHandle};

use super::*;

#[allow(improper_ctypes)]
extern "C" {
    fn TIFFError(module: *const c_char, fmt: *const c_char, ...);
    fn TIFFErrorExt(fd: ThandleT, module: *const c_char, fmt: *const c_char, ...);
    fn TIFFErrorExtR(tif: *mut TiffHandle, module: *const c_char, fmt: *const c_char, ...);
    fn TIFFWarning(module: *const c_char, fmt: *const c_char, ...);
    fn TIFFWarningExt(fd: ThandleT, module: *const c_char, fmt: *const c_char, ...);
    fn TIFFWarningExtR(tif: *mut TiffHandle, module: *const c_char, fmt: *const c_char, ...);
    fn vsnprintf(s: *mut c_char, n: usize, format: *const c_char, arg: *mut c_void) -> c_int;
}

#[derive(Default)]
struct HandlerLog {
    extr_err: Vec<String>,
    glob_err: Vec<String>,
    ext_err: Vec<(usize, String)>,
    glob_warn: Vec<String>,
    ext_warn: Vec<(usize, String)>,
    stop_extr: c_int,
}

static LOG_STATE: Mutex<Option<(ThreadId, usize)>> = Mutex::new(None);

fn with_active_log(f: impl FnOnce(&mut HandlerLog)) {
    let guard = LOG_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((tid, ptr)) = *guard {
        if tid == std::thread::current().id() && ptr != 0 {
            // SAFETY: Protected by `LOG_STATE` and active only on the owning test thread.
            f(unsafe { &mut *(ptr as *mut HandlerLog) });
        }
    }
}

unsafe fn fmt_c(fmt: *const c_char, ap: *mut c_void) -> String {
    let mut buf = [0_u8; 256];
    // SAFETY: `buf` is valid for 256 writable bytes; `fmt`/`ap` come from C varargs shim.
    let _ = unsafe { vsnprintf(buf.as_mut_ptr() as *mut c_char, buf.len(), fmt, ap) };
    // SAFETY: `vsnprintf` guarantees NUL termination within `buf`.
    unsafe { CStr::from_ptr(buf.as_ptr() as *const c_char) }
        .to_string_lossy()
        .into_owned()
}

unsafe fn opt_cstr(ptr: *const c_char) -> String {
    if ptr.is_null() {
        String::new()
    } else {
        // SAFETY: Non-null C string pointer provided by caller.
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

unsafe extern "C-unwind" fn rec_glob_err(module: *const c_char, fmt: *const c_char, ap: *mut c_void) {
    // SAFETY: `module`/`fmt`/`ap` come from C varargs shim for the duration of dispatch.
    unsafe {
        let mod_s = opt_cstr(module);
        let msg = fmt_c(fmt, ap);
        with_active_log(|log| log.glob_err.push(format!("{mod_s}:{msg}")));
    }
}

unsafe extern "C-unwind" fn rec_ext_err(
    cd: ThandleT,
    module: *const c_char,
    fmt: *const c_char,
    ap: *mut c_void,
) {
    // SAFETY: `module`/`fmt`/`ap` come from C varargs shim for the duration of dispatch.
    unsafe {
        let mod_s = opt_cstr(module);
        let msg = fmt_c(fmt, ap);
        with_active_log(|log| log.ext_err.push((cd as usize, format!("{mod_s}:{msg}"))));
    }
}

unsafe extern "C-unwind" fn rec_glob_warn(module: *const c_char, fmt: *const c_char, ap: *mut c_void) {
    // SAFETY: `module`/`fmt`/`ap` come from C varargs shim for the duration of dispatch.
    unsafe {
        let mod_s = opt_cstr(module);
        let msg = fmt_c(fmt, ap);
        with_active_log(|log| log.glob_warn.push(format!("{mod_s}:{msg}")));
    }
}

unsafe extern "C-unwind" fn rec_ext_warn(
    cd: ThandleT,
    module: *const c_char,
    fmt: *const c_char,
    ap: *mut c_void,
) {
    // SAFETY: `module`/`fmt`/`ap` come from C varargs shim for the duration of dispatch.
    unsafe {
        let mod_s = opt_cstr(module);
        let msg = fmt_c(fmt, ap);
        with_active_log(|log| log.ext_warn.push((cd as usize, format!("{mod_s}:{msg}"))));
    }
}

unsafe extern "C-unwind" fn rec_extr(
    _tif: *mut TiffHandle,
    ud: *mut c_void,
    module: *const c_char,
    fmt: *const c_char,
    ap: *mut c_void,
) -> c_int {
    // SAFETY: `ud` points to live `HandlerLog` for duration of test; `module`/`fmt`/`ap` valid.
    unsafe {
        let log = &mut *(ud as *mut HandlerLog);
        let mod_s = opt_cstr(module);
        let msg = fmt_c(fmt, ap);
        log.extr_err.push(format!("{mod_s}:{msg}"));
        log.stop_extr
    }
}

#[test]
fn test_global_handlers_va_copy_and_extr_stop_semantics() {
    let _lock = DIAG_HANDLER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut log = HandlerLog::default();
    struct LogResetGuard;
    impl Drop for LogResetGuard {
        fn drop(&mut self) {
            *LOG_STATE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
    // SAFETY: Test holds `DIAG_HANDLER_TEST_LOCK`; `log` and `tif` outlive all dispatches below.
    unsafe {
        *LOG_STATE.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((std::thread::current().id(), &raw mut log as usize));
        let _log_guard = LogResetGuard;

        assert!(libtiff_rs_get_error_handler().is_some());
        assert!(libtiff_rs_get_warning_handler().is_some());
        assert!(libtiff_rs_get_error_handler_ext().is_none());
        assert!(libtiff_rs_get_warning_handler_ext().is_none());

        let prev_ge = TIFFSetErrorHandler(Some(rec_glob_err));
        let prev_ee = TIFFSetErrorHandlerExt(Some(rec_ext_err));
        let prev_gw = TIFFSetWarningHandler(Some(rec_glob_warn));
        let prev_ew = TIFFSetWarningHandlerExt(Some(rec_ext_warn));
        assert!(prev_ge.is_some());
        assert!(prev_gw.is_some());

        TIFFError(c"E".as_ptr(), c"%d %s".as_ptr(), 42 as c_int, c"ok".as_ptr());
        TIFFErrorExt(
            0xCAFE as ThandleT,
            c"EE".as_ptr(),
            c"x=%u".as_ptr(),
            7_u32,
        );
        TIFFWarning(c"W".as_ptr(), c"warn=%s".as_ptr(), c"hi".as_ptr());
        TIFFWarningExt(
            0xBEEF as ThandleT,
            c"WE".as_ptr(),
            c"n=%d".as_ptr(),
            99 as c_int,
        );
        assert_eq!(log.glob_err, vec!["E:42 ok", "EE:x=7"]);
        assert_eq!(
            log.ext_err,
            vec![(0, "E:42 ok".into()), (0xCAFE, "EE:x=7".into())]
        );
        assert_eq!(log.glob_warn, vec!["W:warn=hi", "WE:n=99"]);
        assert_eq!(
            log.ext_warn,
            vec![(0, "W:warn=hi".into()), (0xBEEF, "WE:n=99".into())]
        );

        let tif = Box::into_raw(Box::new(TiffHandle::new(
            "err.tif",
            0,
            -1,
            Arc::new(AtomicUsize::new(0x1234)),
            Arc::new(AtomicUsize::new(0)),
            ClientProcs::default(),
            HandleOpenOpts {
                errorhandler: Some(rec_extr),
                errorhandler_user_data: &raw mut log as usize,
                warnhandler: Some(rec_extr),
                warnhandler_user_data: &raw mut log as usize,
                ..HandleOpenOpts::default()
            },
            None,
        )));
        (*tif).bind_self_ptr(tif);

        log.stop_extr = 0;
        TIFFErrorExtR(tif, c"ER".as_ptr(), c"%s=%d".as_ptr(), c"v".as_ptr(), 3 as c_int);
        TIFFWarningExtR(tif, c"WR".as_ptr(), c"%s=%d".as_ptr(), c"w".as_ptr(), 4 as c_int);
        assert_eq!(log.extr_err, vec!["ER:v=3", "WR:w=4"]);
        assert_eq!(log.glob_err.last().map(String::as_str), Some("ER:v=3"));
        assert_eq!(log.ext_err.last(), Some(&(0x1234, "ER:v=3".into())));
        assert_eq!(log.glob_warn.last().map(String::as_str), Some("WR:w=4"));

        let before_glob = log.glob_err.len();
        log.stop_extr = 1;
        TIFFErrorExtR(tif, c"ER2".as_ptr(), c"stop".as_ptr());
        TIFFWarningExtR(tif, c"WR2".as_ptr(), c"stop".as_ptr());
        assert_eq!(log.glob_err.len(), before_glob);

        let _ = TIFFSetErrorHandler(None);
        let _ = TIFFSetErrorHandlerExt(None);
        let _ = TIFFSetWarningHandler(None);
        let _ = TIFFSetWarningHandlerExt(None);
        TIFFError(c"None".as_ptr(), c"ignored".as_ptr());
        TIFFWarning(c"None".as_ptr(), c"ignored".as_ptr());

        let mut h_out: TIFFErrorHandlerExtR = None;
        let mut ud_out: *mut c_void = null_mut();
        let mut cd_out: ThandleT = null_mut();
        libtiff_rs_handle_diag_extract(null_mut(), 1, &mut h_out, &mut ud_out, &mut cd_out);
        assert!(h_out.is_none());
        libtiff_rs_handle_diag_extract(tif, 1, &mut h_out, &mut ud_out, &mut cd_out);
        assert!(h_out.is_some());
        assert_eq!(cd_out, 0x1234 as ThandleT);
        libtiff_rs_handle_diag_extract(tif, 0, null_mut(), null_mut(), null_mut());

        let _ = TIFFSetErrorHandler(prev_ge);
        let _ = TIFFSetErrorHandlerExt(prev_ee);
        let _ = TIFFSetWarningHandler(prev_gw);
        let _ = TIFFSetWarningHandlerExt(prev_ew);
        TIFFError(null(), c"default-err-null-mod".as_ptr());
        TIFFWarning(c"Mod".as_ptr(), c"default-warn".as_ptr());
        // NULL module and NULL fmt must safely return without crashing (`#15`).
        TIFFWarning(null(), c"warn-null-mod".as_ptr());
        TIFFError(c"NullFmtErr".as_ptr(), null());
        TIFFWarning(c"NullFmtWarn".as_ptr(), null());

        drop(Box::from_raw(tif));
        drop(_log_guard);
    }
}
