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

use std::ffi::{CStr, CString};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;

use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::tags::{TiffDataType, TIFFTAG_EXIFIFD};
use tiff_io::field::FieldRegistry;
use tiff_io::stream::{ClientIoOps, SeekOrigin};

use crate::DIAG_HANDLER_TEST_LOCK;

use super::*;

#[derive(Default)]
struct CapturedDiag {
    extr_calls: usize,
    global_calls: usize,
    last_msg: String,
    extr_stop: c_int,
}

static CAPTURE_STATE: Mutex<Option<(ThreadId, usize)>> = Mutex::new(None);

unsafe extern "C-unwind" fn capture_extr_handler(
    _tif: *mut TiffHandle,
    ud: *mut c_void,
    module: *const c_char,
    fmt: *const c_char,
    ap: *mut c_void,
) -> c_int {
    unsafe extern "C" {
        fn vsnprintf(s: *mut c_char, n: usize, format: *const c_char, arg: *mut c_void) -> c_int;
    }
    // SAFETY: `ud`, `fmt`, `ap`, and nullable `module` are valid for the duration of the dispatch.
    unsafe {
        let state = &mut *(ud as *mut CapturedDiag);
        state.extr_calls += 1;
        let mut buf = [0_u8; 512];
        let n = vsnprintf(buf.as_mut_ptr() as *mut c_char, buf.len(), fmt, ap);
        let mod_s = if module.is_null() {
            String::new()
        } else {
            CStr::from_ptr(module).to_string_lossy().into_owned()
        };
        let msg_s = if n >= 0 {
            CStr::from_ptr(buf.as_ptr() as *const c_char)
                .to_string_lossy()
                .into_owned()
        } else {
            String::new()
        };
        state.last_msg = format!("{mod_s}:{msg_s}");
        state.extr_stop
    }
}

unsafe extern "C-unwind" fn capture_global_handler(
    module: *const c_char,
    fmt: *const c_char,
    ap: *mut c_void,
) {
    unsafe extern "C" {
        fn vsnprintf(s: *mut c_char, n: usize, format: *const c_char, arg: *mut c_void) -> c_int;
    }
    // SAFETY: Serialized via `DIAG_HANDLER_TEST_LOCK` and `CAPTURE_STATE` on the owning thread.
    unsafe {
        let cap_guard = CAPTURE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let Some((tid, cap_addr)) = *cap_guard else {
            return;
        };
        if tid != std::thread::current().id() || cap_addr == 0 {
            return;
        }
        let state = &mut *(cap_addr as *mut CapturedDiag);
        state.global_calls += 1;
        let mut buf = [0_u8; 512];
        let _ = vsnprintf(buf.as_mut_ptr() as *mut c_char, buf.len(), fmt, ap);
        let mod_s = if module.is_null() {
            String::new()
        } else {
            CStr::from_ptr(module).to_string_lossy().into_owned()
        };
        let msg_s = CStr::from_ptr(buf.as_ptr() as *const c_char)
            .to_string_lossy()
            .into_owned();
        state.last_msg = format!("{mod_s}:{msg_s}");
    }
}

#[test]
fn test_c_struct_defaults_field_info_and_open_opts() {
    let opts_def = CTiffOpenOptions::default();
    assert!(opts_def.errorhandler.is_none());
    assert!(opts_def.warnhandler.is_none());
    assert!(opts_def.errorhandler_user_data.is_null());
    assert!(opts_def.warnhandler_user_data.is_null());
    assert_eq!(opts_def.max_single_mem_alloc, 0);
    assert_eq!(opts_def.max_cumulated_mem_alloc, 0);
    assert_eq!(opts_def.warn_about_unknown_tags, 0);

    let (h0, r0) = HandleOpenOpts::from_c_opts(None);
    assert_eq!(h0.max_single_mem_alloc, 0);
    assert!(!r0.warn_about_unknown_tags);

    let custom_c = CTiffOpenOptions {
        errorhandler: Some(capture_extr_handler),
        errorhandler_user_data: 0x1234 as *mut c_void,
        warnhandler: Some(capture_extr_handler),
        warnhandler_user_data: 0x5678 as *mut c_void,
        max_single_mem_alloc: 4096,
        max_cumulated_mem_alloc: -5,
        warn_about_unknown_tags: 1,
    };
    let (h1, r1) = HandleOpenOpts::from_c_opts(Some(&custom_c));
    assert_eq!(h1.max_single_mem_alloc, 4096);
    assert_eq!(h1.max_cumulated_mem_alloc, 0);
    assert!(h1.warn_about_unknown_tags);
    assert_eq!(h1.errorhandler_user_data, 0x1234);
    assert_eq!(h1.warnhandler_user_data, 0x5678);
    assert_eq!(r1.max_single_mem_alloc, 4096);

    let tm = CTiffTagMethods::default();
    let valid_name = c"MyCustomTag";
    let fi_ok = CTiffFieldInfo {
        field_tag: 65001,
        field_readcount: 1,
        field_writecount: 1,
        field_type: c_int::from(TiffDataType::Long as u16),
        field_bit: 65,
        field_oktochange: 1,
        field_passcount: 0,
        field_name: valid_name.as_ptr(),
    };
    let fi_null_name = CTiffFieldInfo {
        field_name: null(),
        ..fi_ok
    };
    let fi_neg_type = CTiffFieldInfo {
        field_type: -1,
        ..fi_ok
    };
    let fi_unknown_type = CTiffFieldInfo {
        field_type: 14,
        ..fi_ok
    };
    // SAFETY: Default placeholder C shims and static `CTiffFieldInfo` inputs are valid.
    unsafe {
        assert_eq!((tm.vsetfield.unwrap())(null_mut(), 0, null_mut()), 0);
        assert_eq!((tm.vgetfield.unwrap())(null_mut(), 0, null_mut()), 0);
        assert!(tm.printdir.is_none());

        let parsed = fi_ok.to_field_info().unwrap();
        assert_eq!(parsed.tag, 65001);
        assert_eq!(parsed.name, "MyCustomTag");
        assert!(parsed.ok_to_change);
        assert!(!parsed.pass_count);

        let parsed_null = fi_null_name.to_field_info().unwrap();
        assert_eq!(parsed_null.name, "Tag 65001");
        assert!(fi_neg_type.to_field_info().is_err());
        assert!(fi_unknown_type.to_field_info().is_err());
    }
}

#[test]
fn test_dir_scratch_arena_field_cache_and_extender_stack() {
    let mut arena = DirScratchArena::default();
    assert_eq!(arena.chunk_count(), 0);
    let empty_slice_ptr = arena.alloc_copy_slice::<u32>(&[]);
    assert!(!empty_slice_ptr.is_null());
    let empty_str_ptr = arena.alloc_c_str("");
    let copied = arena.alloc_copy_slice(&[10_u32, 20, 30]);
    let big = vec![0xAB_u8; 5000];
    let big_ptr = arena.alloc_copy_slice(&big);
    let str_ptr = arena.alloc_c_str("hello_arena");
    assert!(arena.chunk_count() >= 2);

    let reg = FieldRegistry::standard();
    let exif_desc = reg.field_with_tag(TIFFTAG_EXIFIFD).unwrap();
    let mut fcache = FieldCache::default();
    let p1 = fcache.get_or_insert(exif_desc);
    let p2 = fcache.get_or_insert(exif_desc);
    assert_eq!(p1, p2);
    fcache.invalidate();
    let p3 = fcache.get_or_insert(exif_desc);
    assert_eq!(p1, p3);
    assert_eq!(fcache.retired_count(), 0);

    let mut reg_a = FieldRegistry::standard();
    let mut reg_b = FieldRegistry::standard();
    let h_a = 0x1000 as *mut TiffHandle;
    let h_b = 0x2000 as *mut TiffHandle;

    // SAFETY: Arena/FieldCache pointers remain alive prior to clear; `reg_a`/`reg_b` live in scope.
    unsafe {
        assert_eq!(CStr::from_ptr(empty_str_ptr).to_str().unwrap(), "");
        assert_eq!(std::slice::from_raw_parts(copied, 3), &[10, 20, 30]);
        assert_eq!(*big_ptr.add(4999), 0xAB);
        assert_eq!(CStr::from_ptr(str_ptr).to_str().unwrap(), "hello_arena");
        arena.clear();
        assert_eq!(arena.chunk_count(), 0);

        // Per-tag arena slots (`free_tag` only frees that tag's allocations) and empty strile cache.
        let p_t1 = arena.alloc_copy_slice_for_tag(100, &[1_u32, 2, 3]);
        assert!(!p_t1.is_null());
        let p_t2 = arena.alloc_copy_slice_for_tag(200, &[40_u32, 50]);
        arena.free_tag(100);
        assert_eq!(std::slice::from_raw_parts(p_t2, 2), &[40, 50]);
        assert!(arena.store_strile_cache(273, 1, &[], 0).is_null());
        arena.clear();

        assert_eq!((*p1).field_tag, TIFFTAG_EXIFIFD);
        assert!(!(*p1).field_subfields.is_null());
        assert!((*(*p1).field_subfields).count > 0);
        assert_eq!((*p3).field_tag, TIFFTAG_EXIFIFD);
        assert_eq!(CStr::from_ptr((*p3).field_name).to_str().unwrap(), "EXIFIFDOffset");
        let mut modified = exif_desc.clone();
        modified.name = std::borrow::Cow::Borrowed("EXIFRenamed");
        let p_rep = fcache.get_or_insert(&modified);
        assert_ne!(p_rep, p1);
        assert_eq!(fcache.retired_count(), 1);
        fcache.clear_all();

        assert!(active_extender_registry(h_a).is_none());
        {
            let _ga = push_active_extender(h_a, &mut reg_a);
            let _gb = push_active_extender(h_b, &mut reg_b);
            assert_eq!(active_extender_registry(h_a), Some(&raw mut reg_a));
            assert_eq!(active_extender_registry(h_b), Some(&raw mut reg_b));
            assert!(active_extender_registry(null()).is_none());
        }
        assert!(active_extender_registry(h_a).is_none());
        assert!(active_extender_registry(h_b).is_none());
    }
}

#[test]
fn test_client_io_ops_and_tiff_handle_slots() {
    struct MockTarget {
        data: Vec<u8>,
        pos: usize,
        fail_close: bool,
        fail_size: bool,
    }
    unsafe extern "C-unwind" fn mock_read(cd: ThandleT, buf: *mut c_void, len: TmsizeT) -> TmsizeT {
        // SAFETY: `cd` points to live `MockTarget` and `buf` is valid for `len` bytes.
        unsafe {
            let m = &mut *(cd as *mut MockTarget);
            if len < 0 || m.pos > m.data.len() {
                return -1;
            }
            let avail = (m.data.len() - m.pos).min(len as usize);
            std::ptr::copy_nonoverlapping(m.data.as_ptr().add(m.pos), buf as *mut u8, avail);
            m.pos += avail;
            avail as TmsizeT
        }
    }
    unsafe extern "C-unwind" fn mock_write(cd: ThandleT, buf: *mut c_void, len: TmsizeT) -> TmsizeT {
        // SAFETY: `cd` points to live `MockTarget` and `buf` is valid for `len` bytes.
        unsafe {
            let m = &mut *(cd as *mut MockTarget);
            if len < 0 {
                return -1;
            }
            let end = m.pos + (len as usize);
            if end > m.data.len() {
                m.data.resize(end, 0);
            }
            std::ptr::copy_nonoverlapping(
                buf as *const u8,
                m.data.as_mut_ptr().add(m.pos),
                len as usize,
            );
            m.pos = end;
            len
        }
    }
    unsafe extern "C-unwind" fn mock_seek(cd: ThandleT, off: ToffT, origin: c_int) -> ToffT {
        // SAFETY: `cd` points to live `MockTarget`.
        let m = unsafe { &mut *(cd as *mut MockTarget) };
        let base = match origin {
            0 => 0_i64,
            1 => m.pos as i64,
            2 => m.data.len() as i64,
            _ => return u64::MAX,
        };
        let next = base + (off as i64);
        if next < 0 {
            return u64::MAX;
        }
        m.pos = next as usize;
        next as u64
    }
    unsafe extern "C-unwind" fn mock_close(cd: ThandleT) -> c_int {
        // SAFETY: `cd` points to live `MockTarget`.
        let m = unsafe { &*(cd as *const MockTarget) };
        if m.fail_close { -1 } else { 0 }
    }
    unsafe extern "C-unwind" fn mock_size(cd: ThandleT) -> ToffT {
        // SAFETY: `cd` points to live `MockTarget`.
        let m = unsafe { &*(cd as *const MockTarget) };
        if m.fail_size { u64::MAX } else { m.data.len() as u64 }
    }
    unsafe extern "C-unwind" fn bad_rw(_: ThandleT, _: *mut c_void, _: TmsizeT) -> TmsizeT {
        -1
    }

    let mut target = Box::new(MockTarget {
        data: vec![1, 2, 3, 4],
        pos: 0,
        fail_close: false,
        fail_size: false,
    });
    let cd_arc = Arc::new(AtomicUsize::new(&mut *target as *mut MockTarget as usize));
    let mut ops = CClientIoOps::new(
        Arc::clone(&cd_arc),
        ClientProcs {
            read_proc: Some(mock_read),
            write_proc: Some(mock_write),
            seek_proc: Some(mock_seek),
            close_proc: Some(mock_close),
            size_proc: Some(mock_size),
            map_proc: None,
            unmap_proc: None,
        },
    );
    let mut rbuf = [0_u8; 2];
    assert_eq!(ops.read(&mut rbuf).unwrap(), 2);
    assert_eq!(rbuf, [1, 2]);
    assert_eq!(ops.seek(1, SeekOrigin::Current).unwrap(), 3);
    assert_eq!(ops.seek(0, SeekOrigin::End).unwrap(), 4);
    assert_eq!(ops.write(&[5, 6]).unwrap(), 2);
    assert_eq!(ops.size().unwrap(), 6);
    assert_eq!(ops.seek(0, SeekOrigin::Start).unwrap(), 0);
    ops.close().unwrap();

    target.fail_close = true;
    target.fail_size = true;
    assert!(ops.close().is_err());
    assert!(ops.size().is_err());

    let mut bad_ops = CClientIoOps::new(
        Arc::clone(&cd_arc),
        ClientProcs {
            read_proc: Some(bad_rw),
            write_proc: Some(bad_rw),
            seek_proc: Some(mock_seek),
            ..ClientProcs::default()
        },
    );
    assert!(bad_ops.read(&mut rbuf).is_err());
    assert!(bad_ops.write(&[1]).is_err());
    assert!(bad_ops.seek(u64::MAX, SeekOrigin::Start).is_err());

    unsafe extern "C-unwind" fn over_rw(_: ThandleT, _: *mut c_void, len: TmsizeT) -> TmsizeT {
        len.saturating_add(1)
    }
    let mut over_ops = CClientIoOps::new(
        Arc::clone(&cd_arc),
        ClientProcs {
            read_proc: Some(over_rw),
            write_proc: Some(over_rw),
            ..ClientProcs::default()
        },
    );
    assert!(over_ops.read(&mut rbuf).is_err());
    assert!(over_ops.write(&[1]).is_err());

    {
        let mut cleanup_target = Box::new(MockTarget {
            data: Vec::new(),
            pos: 0,
            fail_close: false,
            fail_size: false,
        });
        let cleanup_cd = Arc::new(AtomicUsize::new(
            &mut *cleanup_target as *mut MockTarget as usize,
        ));
        let cleanup_ops = CClientIoOps::new(
            cleanup_cd,
            ClientProcs {
                read_proc: Some(mock_read),
                write_proc: Some(mock_write),
                seek_proc: Some(mock_seek),
                close_proc: Some(mock_close),
                size_proc: Some(mock_size),
                map_proc: None,
                unmap_proc: None,
            },
        );
        let client_io =
            tiff_io::stream::ClientCallbackIo::new(Box::new(cleanup_ops), "cleanup_doc.tif");
        let mut cleanup_doc = TiffDocument::open_client(
            client_io,
            "w",
            tiff_core::alloc::OpenOptions::default(),
            Arc::new(CapiDiagnosticHandler::new(
                Arc::new(AtomicUsize::new(0)),
                Arc::new(AtomicUsize::new(0)),
                HandleOpenOpts::default(),
            )),
            None,
            0,
            None,
        )
        .expect("open cleanup_doc");
        cleanup_handle_doc_caches(&mut cleanup_doc);
    }

    let mut empty_ops = CClientIoOps::new(Arc::new(AtomicUsize::new(0)), ClientProcs::default());
    assert!(empty_ops.read(&mut rbuf).is_err());
    assert!(empty_ops.write(&[1]).is_err());
    assert!(empty_ops.seek(0, SeekOrigin::Start).is_err());
    assert_eq!(empty_ops.size().unwrap(), 0);
    empty_ops.close().unwrap();

    // Test TiffHandle slots, filenames, client_info, reset_dir_caches, and Drop clearing slot.
    let tif_slot = Arc::new(AtomicUsize::new(0));
    let handle = Box::into_raw(Box::new(TiffHandle::new(
        "first.tif",
        0,
        7,
        Arc::clone(&cd_arc),
        Arc::clone(&tif_slot),
        ClientProcs::default(),
        HandleOpenOpts::default(),
        None,
    )));
    // SAFETY: `handle` was allocated with `Box::into_raw` and is freed with `Box::from_raw`.
    unsafe {
        (*handle).bind_self_ptr(handle);
        assert_eq!(tif_slot.load(Ordering::Acquire), handle as usize);
        assert_eq!(
            CStr::from_ptr((*handle).filename_ptr()).to_str().unwrap(),
            "first.tif"
        );
        let prev = (*handle).set_filename(c"second.tif");
        assert_eq!(CStr::from_ptr(prev).to_str().unwrap(), "first.tif");
        assert_eq!(
            CStr::from_ptr((*handle).filename_ptr()).to_str().unwrap(),
            "second.tif"
        );

        let key = c"icc";
        assert!((*handle).get_client_info(key).is_null());
        (*handle).set_client_info(0x1111 as *mut c_void, key);
        assert_eq!((*handle).get_client_info(key), 0x1111 as *mut c_void);
        (*handle).set_client_info(0x2222 as *mut c_void, key);
        assert_eq!((*handle).get_client_info(key), 0x2222 as *mut c_void);

        (*handle).cur_row.set(42);
        (*handle).dir_arena.borrow_mut().alloc_c_str("temp");
        (*handle).dir_arena.borrow_mut().alloc_raw(4096, 8);
        let _ = (*handle)
            .dir_arena
            .borrow_mut()
            .alloc_copy_slice_for_tag::<u16>(700, &[]);
        (*handle).reset_dir_caches();
        assert_eq!((*handle).cur_row.get(), u32::MAX);
        assert_eq!((*handle).dir_arena.borrow().chunk_count(), 0);

        // Cover `FieldCache` subfield cleanup (`arr.fields`) and null `free_cached_storage`.
        let sub_desc = tiff_io::field::FieldRegistry::standard()
            .find_field(TIFFTAG_EXIFIFD, TiffDataType::Notype)
            .cloned()
            .expect("ExifIFD descriptor");
        let parent_with_subs = tiff_io::field::FieldDescriptor {
            sub_fields: Some(vec![sub_desc]),
            ..tiff_io::field::FieldRegistry::standard()
                .find_field(TIFFTAG_EXIFIFD, TiffDataType::Notype)
                .cloned()
                .unwrap()
        };
        let mut fc = FieldCache::new();
        let cached_sub = fc.get_or_insert(&parent_with_subs);
        assert!(!(*cached_sub).field_subfields.is_null());
        drop(fc);
        free_cached_storage(null_mut());

        drop(Box::from_raw(handle));
    }
    assert_eq!(tif_slot.load(Ordering::Acquire), 0);
}

#[test]
fn test_capi_diagnostic_dispatch_all_arg_shapes_and_ffi_guards() {
    let _lock = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    struct CaptureResetGuard;
    impl Drop for CaptureResetGuard {
        fn drop(&mut self) {
            *CAPTURE_STATE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
    let mut cap = CapturedDiag::default();
    let tif_slot = Arc::new(AtomicUsize::new(0));
    let cd_slot = Arc::new(AtomicUsize::new(0));
    let opts = HandleOpenOpts {
        errorhandler: Some(capture_extr_handler),
        errorhandler_user_data: &raw mut cap as usize,
        warnhandler: Some(capture_extr_handler),
        warnhandler_user_data: &raw mut cap as usize,
        ..HandleOpenOpts::default()
    };
    let handle = Box::into_raw(Box::new(TiffHandle::new(
        "diag.tif",
        0,
        -1,
        Arc::clone(&cd_slot),
        Arc::clone(&tif_slot),
        ClientProcs::default(),
        opts,
        None,
    )));

    // SAFETY: Serialized via `DIAG_HANDLER_TEST_LOCK`; `cap` and `handle` stay valid until cleanup.
    unsafe {
        struct GlobalHandlerGuard {
            prev_err: TIFFErrorHandler,
            prev_warn: TIFFErrorHandler,
        }
        impl Drop for GlobalHandlerGuard {
            fn drop(&mut self) {
                // SAFETY: Always restores prior global handlers even if assertions panic.
                unsafe {
                    let _ = crate::error_ffi::TIFFSetErrorHandler(self.prev_err);
                    let _ = crate::error_ffi::TIFFSetWarningHandler(self.prev_warn);
                }
            }
        }
        let prev_err = crate::error_ffi::TIFFSetErrorHandler(Some(capture_global_handler));
        let prev_warn = crate::error_ffi::TIFFSetWarningHandler(Some(capture_global_handler));
        let _handler_guard = GlobalHandlerGuard { prev_err, prev_warn };
        *CAPTURE_STATE.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((std::thread::current().id(), &raw mut cap as usize));
        let _cap_guard = CaptureResetGuard;
        (*handle).bind_self_ptr(handle);

        // ExtR stop == 0 falls through to global; ExtR stop == 1 suppresses global.
        cap.extr_stop = 1;
        (*handle).emit_error("FallbackMod", &TiffError::Unsupported("bad feature".into()));
        assert_eq!(cap.extr_calls, 1);
        assert_eq!(cap.global_calls, 0);

        cap.extr_stop = 0;
        let diag_warn = Diagnostic::warning("WMod", "val=%d", vec![DiagArg::I32(-9)]);
        (*handle).emit_diag(&diag_warn);
        assert_eq!(cap.extr_calls, 2);
        assert_eq!(cap.global_calls, 1);
        assert_eq!(cap.last_msg, "WMod:val=-9");

        // Null handle path uses global handlers only.
        let diag_null = Diagnostic::error("GMod", "u=%u %ld %lu %s", vec![
            DiagArg::U32(5),
            DiagArg::I64(-10),
            DiagArg::U64(99),
            DiagArg::Str("ok".into()),
        ]);
        emit_diagnostic_for_handle(null_mut(), &diag_null);
        assert_eq!(cap.last_msg, "GMod:u=5 -10 99 ok");

        // 0, 2, 3, 5, 6 non-float args and all 1..=3 float combinations + >6 / >3-with-float fallback.
        let shapes = [
            Diagnostic::error("S0", "plain", vec![]),
            Diagnostic::error("S1", "%d", vec![DiagArg::I32(1)]),
            Diagnostic::error("S2", "%d/%s", vec![DiagArg::I32(1), DiagArg::Str("a".into())]),
            Diagnostic::error("S3", "%d %d %d", vec![
                DiagArg::I32(1),
                DiagArg::I32(2),
                DiagArg::I32(3),
            ]),
            Diagnostic::error("S4", "%d %d %d %d", vec![
                DiagArg::I32(1),
                DiagArg::I32(2),
                DiagArg::I32(3),
                DiagArg::I32(4),
            ]),
            Diagnostic::error("S5", "%d %d %d %d %d", vec![
                DiagArg::I32(1),
                DiagArg::I32(2),
                DiagArg::I32(3),
                DiagArg::I32(4),
                DiagArg::I32(5),
            ]),
            Diagnostic::error("S6", "%d %d %d %d %d %d", vec![
                DiagArg::I32(1),
                DiagArg::I32(2),
                DiagArg::I32(3),
                DiagArg::I32(4),
                DiagArg::I32(5),
                DiagArg::I32(6),
            ]),
            Diagnostic::error("F1", "%.1f", vec![DiagArg::F64(1.5)]),
            Diagnostic::error("F2a", "%.1f %d", vec![DiagArg::F64(2.5), DiagArg::I32(7)]),
            Diagnostic::error("F2b", "%d %.1f", vec![DiagArg::I32(7), DiagArg::F64(2.5)]),
            Diagnostic::error("F2c", "%.1f %.1f", vec![DiagArg::F64(1.0), DiagArg::F64(2.0)]),
            Diagnostic::error("F3_1", "%.1f %d %d", vec![DiagArg::F64(1.0), DiagArg::I32(2), DiagArg::I32(3)]),
            Diagnostic::error("F3_2", "%d %.1f %d", vec![DiagArg::I32(1), DiagArg::F64(2.0), DiagArg::I32(3)]),
            Diagnostic::error("F3_3", "%.1f %.1f %d", vec![DiagArg::F64(1.0), DiagArg::F64(2.0), DiagArg::I32(3)]),
            Diagnostic::error("F3_4", "%d %d %.1f", vec![DiagArg::I32(1), DiagArg::I32(2), DiagArg::F64(3.0)]),
            Diagnostic::error("F3_5", "%.1f %d %.1f", vec![DiagArg::F64(1.0), DiagArg::I32(2), DiagArg::F64(3.0)]),
            Diagnostic::error("F3_6", "%d %.1f %.1f", vec![DiagArg::I32(1), DiagArg::F64(2.0), DiagArg::F64(3.0)]),
            Diagnostic::error("F3_7", "%.1f %.1f %.1f", vec![DiagArg::F64(1.0), DiagArg::F64(2.0), DiagArg::F64(3.0)]),
            Diagnostic::error("FB7", "%d %d %d %d %d %d %d", vec![
                DiagArg::I32(1), DiagArg::I32(2), DiagArg::I32(3), DiagArg::I32(4),
                DiagArg::I32(5), DiagArg::I32(6), DiagArg::I32(7),
            ]),
            Diagnostic::error("FB4f", "%d %.1f %d %d", vec![
                DiagArg::I32(1), DiagArg::F64(2.5), DiagArg::I32(3), DiagArg::I32(4),
            ]),
        ];
        for d in &shapes {
            emit_diagnostic_for_handle(null_mut(), d);
            let expected = format!("{}:{}", d.module, d.format_message());
            assert_eq!(cap.last_msg, expected);
        }

        // Also test emit_error when error itself produces empty module, set_filename/Drop,
        // borrow_pipe conflict, release_tracked_bytes via active pipe, and ffi_guard_result panic fallback.
        let prev_err_fallback = Diagnostic::error("", "empty_mod", vec![]);
        emit_diagnostic_for_handle(handle, &prev_err_fallback);
        (*handle).emit_error("FallbackEmptyMod", &TiffError::InvalidIfd("bad ifd".into()));
        assert!(!(*handle).set_filename(c"renamed.tif").is_null());
        assert_eq!(
            ffi_guard_result(handle, "GuardMod", -1, |_| -> TiffResult<c_int> {
                panic!("boom_res")
            }),
            -1
        );
        {
            let _held = (*handle).pipe.borrow_mut();
            assert!((*handle).borrow_pipe("BMod").is_err());
            assert!((*handle).borrow_pipe_mut("BMod").is_err());
        }

        // Cover `release_tracked_bytes` & `invalidate_strile_caches` while `pipe` is active.
        let active_pipe = tiff_codecs::pipeline::TiffPipeline::open(
            Box::new(tiff_io::stream::MemoryIo::new("tracked.tif")),
            "w",
        )
        .expect("open tracked");
        *(*handle).pipe.borrow_mut() = Some(active_pipe);
        let gen = (*handle).dir_gen.get();
        let tracked_ptr = (*handle).dir_arena.borrow_mut().store_strile_cache(
            tiff_core::tags::TIFFTAG_STRIPOFFSETS,
            gen,
            &[8_u64, 16_u64],
            16,
        );
        assert!(!tracked_ptr.is_null());
        (*handle).invalidate_strile_caches();
        let _tracked2 = (*handle).dir_arena.borrow_mut().store_strile_cache(
            tiff_core::tags::TIFFTAG_STRIPBYTECOUNTS,
            gen,
            &[4_u64],
            8,
        );
        (*handle).reset_dir_caches();
        *(*handle).pipe.borrow_mut() = None;

        drop(Box::from_raw(handle));
        drop(_cap_guard);
        drop(_handler_guard);
    }

    // FFI panic guards return safe fallback defaults.
    assert_eq!(ffi_guard_val(99, || -> i32 { panic!("boom") }), 99);
    assert_eq!(ffi_guard_int(|| -> c_int { panic!("boom") }), 0);
    assert_eq!(ffi_guard_neg1(|| -> c_int { panic!("boom") }), -1);
    assert!(ffi_guard_ptr::<u8, _>(|| -> *mut u8 { panic!("boom") }).is_null());
    assert!(ffi_guard_const_ptr::<u8, _>(|| -> *const u8 { panic!("boom") }).is_null());
    ffi_guard_void(|| panic!("boom"));
    let _: TiffResult<()> = Ok(());
    let _ = CString::new("x");

    static CHAIN_HOOK_CALLS: AtomicUsize = AtomicUsize::new(0);
    static SAVED_PREV_VGET: Mutex<TIFFVGetMethod> = Mutex::new(None);
    unsafe extern "C-unwind" fn chaining_vget(
        tif: *mut TiffHandle,
        tag: u32,
        ap: *mut c_void,
    ) -> c_int {
        CHAIN_HOOK_CALLS.fetch_add(1, Ordering::SeqCst);
        let prev = *SAVED_PREV_VGET.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: `prev` was saved from `tag_methods` before overriding and cannot self-loop (`F1`).
        unsafe { prev.unwrap()(tif, tag, ap) }
    }
    unsafe extern "C-unwind" fn sample_c_extender(tif: *mut TiffHandle) {
        if let Some(reg_ptr) = active_extender_registry(tif) {
            // SAFETY: Pushed by `make_c_doc_tag_extender` with unique `&mut FieldRegistry`.
            let _ = unsafe { &mut *reg_ptr };
        }
        // Verify chaining across repeated `default_directory` calls resets `tag_methods` cleanly (`F1`).
        // SAFETY: `tif` is a live `TiffHandle`.
        unsafe {
            let tm = &mut *(*tif).tag_methods.get();
            assert!(tm.printdir.is_none());
            *SAVED_PREV_VGET.lock().unwrap_or_else(|e| e.into_inner()) = tm.vgetfield;
            tm.vgetfield = Some(chaining_vget);
        }
    }
    struct ExtenderRestoreGuard(TIFFExtendProc);
    impl Drop for ExtenderRestoreGuard {
        fn drop(&mut self) {
            let _ = set_c_tag_extender(self.0);
        }
    }
    let slot = Arc::new(AtomicUsize::new(0));
    let mut dummy_handle = TiffHandle::new(
        "ext.tif",
        0,
        -1,
        Arc::new(AtomicUsize::new(0)),
        Arc::clone(&slot),
        ClientProcs::default(),
        HandleOpenOpts::default(),
        None,
    );
    let _ext_guard = ExtenderRestoreGuard(set_c_tag_extender(Some(sample_c_extender)));
    assert!(get_c_tag_extender().is_some());
    let doc_ext = make_c_doc_tag_extender(Arc::clone(&slot));
    let mut reg = FieldRegistry::core_tiff();
    let ident = tiff_io::DocIdentity {
        name: "ext.tif".into(),
        mode: tiff_io::OpenMode::parse("r").expect("mode"),
        clientdata_token: 0,
    };
    doc_ext(&mut reg, &ident).expect("null ptr slot no-ops");
    slot.store(&mut dummy_handle as *mut TiffHandle as usize, Ordering::Release);
    doc_ext(&mut reg, &ident).expect("first bound extender executes");
    doc_ext(&mut reg, &ident).expect("second bound extender resets tag_methods before call");
    // Chained `vgetfield` points to default shim, NOT `chaining_vget` again!
    let chained = *SAVED_PREV_VGET.lock().unwrap_or_else(|e| e.into_inner());
    assert!(chained.is_some());
    assert!(!std::ptr::fn_addr_eq(
        chained.unwrap(),
        chaining_vget as unsafe extern "C-unwind" fn(*mut TiffHandle, u32, *mut c_void) -> c_int
    ));
    drop(_ext_guard);
    assert!(get_c_tag_extender().is_none());
}
