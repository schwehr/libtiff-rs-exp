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
use std::ffi::{c_void, CStr};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;
use tiff_codecs::pipeline::TiffPipeline;
use tiff_codecs::registry::CodecRegistry;
use tiff_core::alloc::OpenOptions;
use tiff_core::error::TiffResult;
use tiff_core::tags::{
    COMPRESSION_ADOBE_DEFLATE, COMPRESSION_DEFLATE, COMPRESSION_JBIG, COMPRESSION_JPEG,
    COMPRESSION_LERC, COMPRESSION_LZMA, COMPRESSION_LZW, COMPRESSION_NONE, COMPRESSION_PACKBITS,
    COMPRESSION_WEBP, COMPRESSION_ZSTD,
};
use tiff_io::stream::{ClientCallbackIo, SeekOrigin};

use crate::alloc_ffi::_TIFFfree;
use crate::error_ffi::TIFFSetErrorHandlerExt;
use crate::handle::{ClientProcs, HandleOpenOpts, TiffHandle};
use crate::DIAG_HANDLER_TEST_LOCK;

static CODEC_TEST_LOCK: Mutex<()> = Mutex::new(());
static LAST_CODEC_ERR: Mutex<Option<String>> = Mutex::new(None);
static CUSTOM_INIT_CALLED: AtomicI32 = AtomicI32::new(0);

unsafe extern "C-unwind" fn capture_err_ext(
    _fd: crate::handle::ThandleT,
    module: *const c_char,
    fmt: *const c_char,
    _ap: *mut c_void,
) {
    let mod_s = if module.is_null() {
        String::new()
    } else {
        // SAFETY: Valid C string from error dispatcher.
        unsafe { CStr::from_ptr(module) }
            .to_string_lossy()
            .into_owned()
    };
    let fmt_s = if fmt.is_null() {
        String::new()
    } else {
        // SAFETY: Valid C string from error dispatcher.
        unsafe { CStr::from_ptr(fmt) }
            .to_string_lossy()
            .into_owned()
    };
    let mut slot = LAST_CODEC_ERR
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *slot = Some(format!("{mod_s}: {fmt_s}"));
}

unsafe extern "C-unwind" fn custom_codec_init(_tif: *mut TiffHandle, scheme: c_int) -> c_int {
    CUSTOM_INIT_CALLED.store(scheme, Ordering::SeqCst);
    1
}

struct MemIo(std::io::Cursor<Vec<u8>>);

impl tiff_io::stream::ClientIoOps for MemIo {
    fn read(&mut self, buf: &mut [u8]) -> TiffResult<usize> {
        std::io::Read::read(&mut self.0, buf).map_err(Into::into)
    }

    fn write(&mut self, data: &[u8]) -> TiffResult<usize> {
        std::io::Write::write(&mut self.0, data).map_err(Into::into)
    }

    fn seek(&mut self, offset: u64, origin: SeekOrigin) -> TiffResult<u64> {
        let pos = match origin {
            SeekOrigin::Start => std::io::SeekFrom::Start(offset),
            SeekOrigin::Current => std::io::SeekFrom::Current(offset as i64),
            SeekOrigin::End => std::io::SeekFrom::End(offset as i64),
        };
        std::io::Seek::seek(&mut self.0, pos).map_err(Into::into)
    }

    fn size(&mut self) -> TiffResult<u64> {
        Ok(self.0.get_ref().len() as u64)
    }

    fn close(&mut self) -> TiffResult<()> {
        Ok(())
    }
}

fn make_mem_handle(mode: &str) -> *mut TiffHandle {
    let client_io = ClientCallbackIo::new(Box::new(MemIo(std::io::Cursor::new(Vec::new()))), "mem");
    let clientdata = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let slot = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let diag = std::sync::Arc::new(crate::handle::CapiDiagnosticHandler::new(
        std::sync::Arc::clone(&slot),
        std::sync::Arc::clone(&clientdata),
        HandleOpenOpts::default(),
    ));
    let doc = tiff_io::directory::TiffDocument::open_client(
        client_io,
        mode,
        OpenOptions::default(),
        diag,
        Some(CodecRegistry::default_registry().as_factory()),
        0,
        None,
    )
    .expect("open writable doc");
    let pipe = TiffPipeline::from_document(doc, CodecRegistry::default_registry().clone());
    let ptr = Box::into_raw(Box::new(TiffHandle::new(
        "mem",
        2,
        -1,
        clientdata,
        slot,
        ClientProcs::default(),
        HandleOpenOpts::default(),
        Some(pipe),
    )));
    // SAFETY: `ptr` was just allocated on heap.
    unsafe { (*ptr).bind_self_ptr(ptr) };
    ptr
}

#[test]
fn test_find_and_is_configured_builtins() {
    let _g = CODEC_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    for &scheme in &[
        COMPRESSION_NONE,
        COMPRESSION_LZW,
        COMPRESSION_JPEG,
        COMPRESSION_ADOBE_DEFLATE,
        COMPRESSION_DEFLATE,
        COMPRESSION_PACKBITS,
        COMPRESSION_LERC,
        COMPRESSION_LZMA,
        COMPRESSION_ZSTD,
        COMPRESSION_WEBP,
    ] {
        // SAFETY: `scheme` is a valid built-in u16 identifier.
        let c = unsafe { TIFFFindCODEC(scheme) };
        assert!(!c.is_null(), "expected builtin codec for {scheme}");
        // SAFETY: `c` is non-null.
        assert_eq!(unsafe { (*c).scheme }, scheme);
        // SAFETY: Safe query.
        assert_eq!(unsafe { TIFFIsCODECConfigured(scheme) }, 1);
    }

    // Unknown scheme must report not found and not configured.
    // SAFETY: Safe lookup.
    assert!(unsafe { TIFFFindCODEC(65432) }.is_null());
    // SAFETY: Safe query.
    assert_eq!(unsafe { TIFFIsCODECConfigured(65432) }, 0);
}

#[test]
fn test_jbig_feature_gate_configured_status() {
    let _g = CODEC_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: Safe lookup.
    let jbig = unsafe { TIFFFindCODEC(COMPRESSION_JBIG) };
    assert!(!jbig.is_null());
    // SAFETY: `jbig` is non-null and its `name` is static NUL-terminated.
    let name = unsafe { CStr::from_ptr((*jbig).name) }
        .to_str()
        .expect("utf8");
    assert!(name.contains("JBIG"));

    let expected = if cfg!(feature = "jbig") { 1 } else { 0 };
    // SAFETY: Safe query.
    assert_eq!(unsafe { TIFFIsCODECConfigured(COMPRESSION_JBIG) }, expected);

    // Exercise unconfigured codec stub, interior-NUL name fallback, and unconfigured built-in predicate.
    assert!(!is_init_configured(Some(c_not_configured_init)));
    // SAFETY: Null handle is intentionally ignored by `c_not_configured_init`.
    assert_eq!(unsafe { c_not_configured_init(null_mut(), 0) }, 1);
    assert!(std::ptr::fn_addr_eq(
        builtin_init_fn(false, COMPRESSION_JBIG),
        c_not_configured_init as unsafe extern "C-unwind" fn(*mut TiffHandle, c_int) -> c_int
    ));
    let fallback_name = leak_c_name("bad\0name");
    // SAFETY: `leak_c_name` returns a `'static` NUL-terminated C string.
    assert_eq!(unsafe { CStr::from_ptr(fallback_name) }, c"unknown");
}

#[test]
fn test_register_override_and_unregister_codec() {
    let _g = CODEC_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);

    // Override a private scheme first, verify LIFO override order and cleanup.
    // SAFETY: Valid C strings and init fn ptr.
    let reg1 = unsafe { TIFFRegisterCODEC(65001, c"MyCustom1".as_ptr(), Some(custom_codec_init)) };
    assert!(!reg1.is_null());
    // SAFETY: Valid C strings and null init fn ptr.
    let reg2 = unsafe { TIFFRegisterCODEC(65001, c"MyCustom2".as_ptr(), None) };
    assert!(!reg2.is_null());

    // Most recently registered (`reg2` with `init == None`) shadows `reg1`.
    // SAFETY: Safe lookup.
    let found = unsafe { TIFFFindCODEC(65001) };
    assert_eq!(found, reg2.cast_const());
    // SAFETY: Safe query (`init == None` -> 0).
    assert_eq!(unsafe { TIFFIsCODECConfigured(65001) }, 0);

    // Unregister `reg2`, revealing `reg1`.
    // SAFETY: `reg2` was returned by `TIFFRegisterCODEC`.
    unsafe { TIFFUnRegisterCODEC(reg2) };
    // SAFETY: Safe lookup.
    assert_eq!(unsafe { TIFFFindCODEC(65001) }, reg1.cast_const());
    // SAFETY: Safe query (`init != None` -> 1).
    assert_eq!(unsafe { TIFFIsCODECConfigured(65001) }, 1);

    // Override a built-in scheme (`COMPRESSION_NONE`) with `init == None` temporarily so
    // `TIFFGetConfiguredCODECs` skips it, exercising the built-in skip branch cleanly.
    // Unregister BEFORE asserting so failures never poison global codec state.
    // SAFETY: Valid C string and null init fn ptr.
    let skip_none = unsafe { TIFFRegisterCODEC(COMPRESSION_NONE, c"DisabledNone".as_ptr(), None) };
    assert!(!skip_none.is_null());

    // Verify `TIFFGetConfiguredCODECs` lists custom codec before sentinel and skips disabled NONE.
    // SAFETY: Allocates NULL-terminated array via `_TIFFmalloc`.
    let list = unsafe { TIFFGetConfiguredCODECs() };
    // SAFETY: `skip_none` was returned by `TIFFRegisterCODEC`.
    unsafe { TIFFUnRegisterCODEC(skip_none) };
    assert!(!list.is_null());
    let mut saw_custom = false;
    let mut saw_none = false;
    let mut saw_lzw = false;
    let mut idx = 0usize;
    loop {
        // SAFETY: `list` is NULL-terminated and bounded.
        let item = unsafe { &*list.add(idx) };
        if item.name.is_null() {
            break;
        }
        if item.scheme == 65001 {
            saw_custom = true;
        }
        if item.scheme == COMPRESSION_NONE {
            saw_none = true;
        }
        if item.scheme == COMPRESSION_LZW {
            saw_lzw = true;
        }
        idx += 1;
    }
    // SAFETY: `list` was allocated with `_TIFFmalloc`.
    unsafe { _TIFFfree(list.cast()) };
    assert!(saw_custom);
    assert!(!saw_none);
    assert!(saw_lzw);

    // SAFETY: `reg1` was returned by `TIFFRegisterCODEC`.
    unsafe { TIFFUnRegisterCODEC(reg1) };
    // SAFETY: Safe lookup after removal.
    assert!(unsafe { TIFFFindCODEC(65001) }.is_null());

    // Error paths: NULL name registration and unregistering unknown/builtin/NULL codecs.
    // SAFETY: Install capture error handler for verification.
    let prev = unsafe { TIFFSetErrorHandlerExt(Some(capture_err_ext)) };
    *LAST_CODEC_ERR
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;

    // SAFETY: Null name handled cleanly.
    assert!(unsafe { TIFFRegisterCODEC(65002, null(), Some(custom_codec_init)) }.is_null());
    assert!(LAST_CODEC_ERR
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_deref()
        .is_some_and(|s| s.contains("TIFFRegisterCODEC")));

    *LAST_CODEC_ERR
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
    // SAFETY: Null pointer handled cleanly.
    unsafe { TIFFUnRegisterCODEC(null_mut()) };
    assert!(LAST_CODEC_ERR
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_deref()
        .is_some_and(|s| s.contains("TIFFUnRegisterCODEC")));

    // Unregistering a static built-in pointer logs error and keeps builtin intact.
    // SAFETY: Lookup built-in.
    let builtin_none = unsafe { TIFFFindCODEC(COMPRESSION_NONE) }.cast_mut();
    *LAST_CODEC_ERR
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
    // SAFETY: Passing built-in static descriptor pointer is safe per API.
    unsafe { TIFFUnRegisterCODEC(builtin_none) };
    assert!(LAST_CODEC_ERR
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_deref()
        .is_some_and(|s| s.contains("TIFFUnRegisterCODEC")));

    // Unregistering a local `CTiffCodec` with NULL `name` exercises `cstr_lossy_or_null` null branch.
    let mut dummy_null_name = CTiffCodec {
        name: null(),
        scheme: 65003,
        init: None,
    };
    *LAST_CODEC_ERR
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
    // SAFETY: Stack `CTiffCodec` is readable for `TIFFUnRegisterCODEC`.
    unsafe { TIFFUnRegisterCODEC(&raw mut dummy_null_name) };
    assert!(LAST_CODEC_ERR
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_deref()
        .is_some_and(|s| s.contains("TIFFUnRegisterCODEC")));

    // SAFETY: Built-in remains configured.
    assert_eq!(unsafe { TIFFIsCODECConfigured(COMPRESSION_NONE) }, 1);

    // SAFETY: Restore prior global error handler.
    unsafe { TIFFSetErrorHandlerExt(prev) };
}

#[test]
fn test_set_compression_scheme_builtin_custom_and_errors() {
    let _g = CODEC_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let tif = make_mem_handle("w");

    // Null handle returns 0.
    // SAFETY: Null handle check.
    assert_eq!(unsafe { TIFFSetCompressionScheme(null_mut(), 1) }, 0);

    // Out-of-range scheme (< 0 or > u16::MAX) returns 0 and emits error.
    // SAFETY: Valid `tif`.
    assert_eq!(unsafe { TIFFSetCompressionScheme(tif, -1) }, 0);
    // SAFETY: Valid `tif`.
    assert_eq!(unsafe { TIFFSetCompressionScheme(tif, 70000) }, 0);

    // Built-in schemes succeed.
    assert_eq!(
        // SAFETY: Valid `tif`.
        unsafe { TIFFSetCompressionScheme(tif, i32::from(COMPRESSION_LZW)) },
        1
    );
    assert_eq!(
        // SAFETY: Valid `tif`.
        unsafe { TIFFSetCompressionScheme(tif, i32::from(COMPRESSION_NONE)) },
        1
    );

    // Custom registered codec with `init` invokes callback.
    CUSTOM_INIT_CALLED.store(0, Ordering::SeqCst);
    // SAFETY: Valid name and callback.
    let custom =
        unsafe { TIFFRegisterCODEC(65100, c"Scheme65100".as_ptr(), Some(custom_codec_init)) };
    // SAFETY: Valid `tif`.
    assert_eq!(unsafe { TIFFSetCompressionScheme(tif, 65100) }, 1);
    assert_eq!(CUSTOM_INIT_CALLED.load(Ordering::SeqCst), 65100);
    // SAFETY: Unregister first custom codec.
    unsafe { TIFFUnRegisterCODEC(custom) };

    // Custom registered codec with `init == None` returns 0.
    // SAFETY: Valid name and null callback.
    let no_init = unsafe { TIFFRegisterCODEC(65101, c"SchemeNoInit".as_ptr(), None) };
    // SAFETY: Valid `tif`.
    assert_eq!(unsafe { TIFFSetCompressionScheme(tif, 65101) }, 0);
    // SAFETY: Cleanup.
    unsafe { TIFFUnRegisterCODEC(no_init) };

    // Built-in JBIG init & unknown scheme (`> 65000`) exercise remaining `TIFFSetCompressionScheme` paths.
    assert_eq!(
        // SAFETY: Valid `tif`.
        unsafe { TIFFSetCompressionScheme(tif, i32::from(COMPRESSION_JBIG)) },
        1
    );
    assert_eq!(
        // SAFETY: Valid `tif` with unconfigured unknown scheme.
        unsafe { TIFFSetCompressionScheme(tif, 65099) },
        1
    );

    // `TIFFSetCompressionScheme` does NOT mutate `TIFFTAG_COMPRESSION` (F22), so calling it inside
    // an EXIF custom dir only runs the codec init hook and succeeds cleanly; conversely,
    // `TIFFSetField(TIFFTAG_COMPRESSION, custom)` invokes `custom_codec_init` and rolls back if it returns 0.
    unsafe extern "C-unwind" fn failing_codec_init(_tif: *mut TiffHandle, _scheme: c_int) -> c_int {
        0
    }
    // SAFETY: Valid `tif`.
    unsafe {
        // `TIFFSetCompressionScheme` (even for LZW / custom schemes above) never mutated `TIFFTAG_COMPRESSION`.
        let mut av = crate::tag_ffi::LibtiffRsArgValue::default();
        assert_eq!(crate::tag_ffi::libtiff_rs_exec_get_field(tif, TIFFTAG_COMPRESSION, 0, &mut av), 1);
        assert_eq!(av.u64_val, u64::from(COMPRESSION_NONE));

        let reg_ok = TIFFRegisterCODEC(65102, c"SetFieldOk".as_ptr(), Some(custom_codec_init));
        let reg_fail = TIFFRegisterCODEC(65103, c"SetFieldFail".as_ptr(), Some(failing_codec_init));
        CUSTOM_INIT_CALLED.store(0, Ordering::SeqCst);
        let tif_w = make_mem_handle("w");
        assert_eq!(
            crate::tag_ffi::libtiff_rs_exec_set_field(
                tif_w,
                TIFFTAG_COMPRESSION,
                &crate::tag_ffi::LibtiffRsArgValue {
                    kind: 3, // LRS_ARG_U16
                    u64_val: 65102,
                    ..Default::default()
                },
            ),
            1
        );
        assert_eq!(CUSTOM_INIT_CALLED.load(Ordering::SeqCst), 65102);
        assert_eq!(
            crate::tag_ffi::libtiff_rs_exec_set_field(
                tif_w,
                TIFFTAG_COMPRESSION,
                &crate::tag_ffi::LibtiffRsArgValue {
                    kind: 3,
                    u64_val: 65103,
                    ..Default::default()
                },
            ),
            0
        );
        // Verify previous value `65102` was restored on `failing_codec_init` returning 0.
        let mut av_w = crate::tag_ffi::LibtiffRsArgValue::default();
        assert_eq!(crate::tag_ffi::libtiff_rs_exec_get_field(tif_w, TIFFTAG_COMPRESSION, 0, &mut av_w), 1);
        assert_eq!(av_w.u64_val, 65102);
        TIFFUnRegisterCODEC(reg_ok);
        TIFFUnRegisterCODEC(reg_fail);
        drop(Box::from_raw(tif_w));

        assert_eq!(crate::dir_ffi::TIFFCreateEXIFDirectory(tif), 0);
        assert_eq!(TIFFSetCompressionScheme(tif, 1), 1);
    }

    // Handle with `pipe == None` returns 0.
    {
        // SAFETY: `tif` is valid.
        let mut pipe = unsafe { (*tif).pipe.borrow_mut() };
        *pipe = None;
    }
    // SAFETY: Valid `tif` with cleared pipeline.
    assert_eq!(unsafe { TIFFSetCompressionScheme(tif, 1) }, 0);

    // SAFETY: Reclaim `tif`.
    drop(unsafe { Box::from_raw(tif) });
}
