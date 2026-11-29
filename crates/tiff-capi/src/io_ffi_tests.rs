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
use std::ffi::CString;
use std::fs::OpenOptions;
use std::io::SeekFrom;
use std::os::unix::io::{FromRawFd, IntoRawFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use tiff_core::tags::{
    COMPRESSION_ADOBE_DEFLATE, COMPRESSION_LZW, COMPRESSION_NONE, COMPRESSION_PIXARLOG,
    COMPRESSION_ZSTD, FILLORDER_LSB2MSB, PHOTOMETRIC_MINISBLACK, PLANARCONFIG_SEPARATE,
    TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION, TIFFTAG_FILLORDER, TIFFTAG_IMAGEDEPTH,
    TIFFTAG_IMAGELENGTH, TIFFTAG_IMAGEWIDTH, TIFFTAG_PHOTOMETRIC, TIFFTAG_PIXARLOGDATAFMT,
    TIFFTAG_PLANARCONFIG, TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLESPERPIXEL, TIFFTAG_STRIPBYTECOUNTS,
    TIFFTAG_STRIPOFFSETS, TIFFTAG_TILEDEPTH, TIFFTAG_TILELENGTH, TIFFTAG_TILEWIDTH,
};
use tiff_io::tag_value::TagValue;

use crate::dir_ffi::{TIFFCreateDirectory, TIFFReadDirectory, TIFFSetupStrips, TIFFWriteDirectory};
use crate::options_ffi::{
    TIFFOpenOptionsAlloc, TIFFOpenOptionsFree, TIFFOpenOptionsSetErrorHandlerExtR,
    TIFFOpenOptionsSetMaxSingleMemAlloc, TIFFOpenOptionsSetWarnAboutUnknownTags,
    TIFFOpenOptionsSetWarningHandlerExtR,
};
use crate::DIAG_HANDLER_TEST_LOCK;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempFileGuard(PathBuf);

impl TempFileGuard {
    fn new(tag: &str) -> Self {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "libtiff_rs_io_ffi_{tag}_{}_{seq}.tif",
            std::process::id()
        ));
        Self(path)
    }

    fn c_path(&self) -> CString {
        CString::new(self.0.as_os_str().as_bytes()).expect("valid temp path")
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct MemClientState {
    data: Vec<u8>,
    pos: u64,
    close_calls: usize,
}

unsafe extern "C-unwind" fn mem_read(cd: ThandleT, buf: *mut c_void, size: TmsizeT) -> TmsizeT {
    if cd.is_null() || buf.is_null() || size < 0 {
        return -1;
    }
    // SAFETY: Caller passes valid `*mut Mutex<MemClientState>`.
    let mutex = unsafe { &*(cd as *const Mutex<MemClientState>) };
    let mut state = mutex.lock().expect("mem lock");
    let start = state.pos as usize;
    if start >= state.data.len() {
        return 0;
    }
    let n = (state.data.len() - start).min(size as usize);
    // SAFETY: Caller guarantees `buf` is writable for `size` bytes.
    let dst = unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), n) };
    dst.copy_from_slice(&state.data[start..start + n]);
    state.pos += n as u64;
    n as TmsizeT
}

unsafe extern "C-unwind" fn mem_write(cd: ThandleT, buf: *mut c_void, size: TmsizeT) -> TmsizeT {
    if cd.is_null() || buf.is_null() || size < 0 {
        return -1;
    }
    // SAFETY: Caller passes valid `*mut Mutex<MemClientState>`.
    let mutex = unsafe { &*(cd as *const Mutex<MemClientState>) };
    let mut state = mutex.lock().expect("mem lock");
    let start = state.pos as usize;
    let len = size as usize;
    if start + len > state.data.len() {
        state.data.resize(start + len, 0);
    }
    // SAFETY: Caller guarantees `buf` is readable for `len` bytes.
    let src = unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), len) };
    state.data[start..start + len].copy_from_slice(src);
    state.pos = (start + len) as u64;
    size
}

unsafe extern "C-unwind" fn mem_seek(cd: ThandleT, offset: ToffT, whence: c_int) -> ToffT {
    if cd.is_null() {
        return u64::MAX;
    }
    // SAFETY: Caller passes valid `*mut Mutex<MemClientState>`.
    let mutex = unsafe { &*(cd as *const Mutex<MemClientState>) };
    let mut state = mutex.lock().expect("mem lock");
    let base: i128 = match whence {
        0 => 0,
        1 => state.pos as i128,
        2 => state.data.len() as i128,
        _ => return u64::MAX,
    };
    let next = base + i128::from(offset as i64);
    if next < 0 {
        return u64::MAX;
    }
    state.pos = next as u64;
    state.pos
}

unsafe extern "C-unwind" fn mem_close(cd: ThandleT) -> c_int {
    if cd.is_null() {
        return -1;
    }
    // SAFETY: Caller passes valid `*mut Mutex<MemClientState>`.
    let mutex = unsafe { &*(cd as *const Mutex<MemClientState>) };
    mutex.lock().expect("mem lock").close_calls += 1;
    0
}

unsafe extern "C-unwind" fn mem_size(cd: ThandleT) -> ToffT {
    if cd.is_null() {
        return u64::MAX;
    }
    // SAFETY: Caller passes valid `*mut Mutex<MemClientState>`.
    let mutex = unsafe { &*(cd as *const Mutex<MemClientState>) };
    mutex.lock().expect("mem lock").data.len() as ToffT
}

fn open_mem_client(state: &Mutex<MemClientState>, mode: &CStr) -> *mut TiffHandle {
    // SAFETY: Valid pointers and callbacks wrapping `state`.
    unsafe {
        TIFFClientOpen(
            c"mem_io.tif".as_ptr(),
            mode.as_ptr(),
            (state as *const Mutex<MemClientState>) as ThandleT,
            Some(mem_read),
            Some(mem_write),
            Some(mem_seek),
            Some(mem_close),
            Some(mem_size),
            None,
            None,
        )
    }
}

fn set_tag(tif: *mut TiffHandle, tag: u32, val: TagValue) {
    // SAFETY: Caller owns valid `tif`.
    let handle = unsafe { &*tif };
    let mut pipe_ref = handle.pipe.borrow_mut();
    let pipe = pipe_ref.as_mut().expect("pipe");
    pipe.set_field(tag, val).expect("set_field");
    handle.sync_doc_flags_from_doc(pipe.doc(), true);
}

unsafe extern "C-unwind" fn record_early_err(
    _tif: *mut TiffHandle,
    user_data: *mut c_void,
    _module: *const c_char,
    _fmt: *const c_char,
    _ap: *mut c_void,
) -> c_int {
    if !user_data.is_null() {
        // SAFETY: `user_data` points to `AtomicUsize`.
        unsafe { &*(user_data as *const AtomicUsize) }.fetch_add(1, Ordering::SeqCst);
    }
    1
}

#[test]
fn test_open_ext_fd_open_cleanup_vs_close_ownership() {
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let err_count = AtomicUsize::new(0);
    // SAFETY: Allocates open options and sets error handler.
    let opts = unsafe { TIFFOpenOptionsAlloc() };
    assert!(!opts.is_null());
    // SAFETY: Valid `opts` and callback/userdata.
    unsafe {
        TIFFOpenOptionsSetErrorHandlerExtR(
            opts,
            Some(record_early_err),
            (&raw const err_count) as *mut c_void,
        );
        TIFFOpenOptionsSetWarningHandlerExtR(opts, Some(record_early_err), null_mut());
        TIFFOpenOptionsSetWarnAboutUnknownTags(opts, 1);
    }

    // 1. Open non-existent file triggers early error handler and returns null.
    let missing = TempFileGuard::new("missing");
    let c_missing = missing.c_path();
    // SAFETY: Valid path/mode/opts pointers.
    assert!(unsafe { TIFFOpenExt(c_missing.as_ptr(), c"r".as_ptr(), opts) }.is_null());
    assert!(err_count.load(Ordering::SeqCst) > 0);

    unsafe extern "C-unwind" fn capture_open_err_text(
        _tif: *mut TiffHandle,
        user_data: *mut c_void,
        _module: *const c_char,
        fmt: *const c_char,
        ap: *mut c_void,
    ) -> c_int {
        unsafe extern "C" {
            fn vsnprintf(s: *mut c_char, n: usize, format: *const c_char, arg: *mut c_void) -> c_int;
        }
        // SAFETY: `user_data` points to `Mutex<Vec<String>>`; `fmt`/`ap` valid for dispatch.
        unsafe {
            let mut buf = [0_u8; 512];
            let _ = vsnprintf(buf.as_mut_ptr().cast(), buf.len(), fmt, ap);
            let s = CStr::from_ptr(buf.as_ptr().cast())
                .to_string_lossy()
                .into_owned();
            (&*(user_data as *const Mutex<Vec<String>>))
                .lock()
                .unwrap()
                .push(s);
        }
        1
    }
    let open_errs = Mutex::new(Vec::<String>::new());
    // SAFETY: Tests missing file error message format (`F24`: no Rust `" (os error ...)"` suffix).
    unsafe {
        let msg_opts = TIFFOpenOptionsAlloc();
        TIFFOpenOptionsSetErrorHandlerExtR(
            msg_opts,
            Some(capture_open_err_text),
            (&raw const open_errs) as *mut c_void,
        );
        assert!(TIFFOpenExt(c_missing.as_ptr(), c"r".as_ptr(), msg_opts).is_null());
        TIFFOpenOptionsFree(msg_opts);
    }
    let captured_msgs = open_errs.lock().unwrap();
    assert!(!captured_msgs.is_empty());
    assert!(
        captured_msgs.iter().all(|m| !m.contains(" (os error ")),
        "unexpected os error suffix in {captured_msgs:?}"
    );

    // 2. Null/bad modes and null paths fail cleanly.
    // SAFETY: Intentionally passing null/invalid pointers.
    unsafe {
        assert!(TIFFOpenExt(null(), c"r".as_ptr(), opts).is_null());
        assert!(TIFFOpenExt(c_missing.as_ptr(), null(), opts).is_null());
        assert!(TIFFOpenExt(c_missing.as_ptr(), c"zzz".as_ptr(), opts).is_null());
        assert!(TIFFOpen(c_missing.as_ptr(), c"r".as_ptr()).is_null());
    }

    // 3. Failed `TIFFFdOpenExt` on invalid/empty file descriptor MUST NOT close caller's fd.
    let empty_tmp = TempFileGuard::new("empty_fd");
    let empty_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&empty_tmp.0)
        .expect("create empty tmp");
    let empty_fd = empty_file.into_raw_fd();
    // SAFETY: `empty_fd` is valid and non-TIFF, must fail without closing `empty_fd`.
    assert!(unsafe { TIFFFdOpenExt(empty_fd, c"empty".as_ptr(), c"r".as_ptr(), opts) }.is_null());
    // Verify `empty_fd` is still open and owned by us cleanly by closing it via `File`.
    // SAFETY: `empty_fd` was NOT closed by `TIFFFdOpenExt`.
    let mut reopened = unsafe { File::from_raw_fd(empty_fd) };
    assert!(reopened.write_all(b"still-open").is_ok());
    drop(reopened);

    // Also test failed `TIFFOpenExt` on non-TIFF existing file.
    // SAFETY: `empty_tmp` contains "still-open" (not valid TIFF).
    assert!(unsafe { TIFFOpenExt(empty_tmp.c_path().as_ptr(), c"r".as_ptr(), opts) }.is_null());

    // 4. Successful `TIFFFdOpen` + `TIFFCleanup` flushes writes WITHOUT closing `fd`.
    let fd_tmp = TempFileGuard::new("fd_cleanup");
    let fd_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&fd_tmp.0)
        .expect("create fd_tmp");
    let raw_fd = fd_file.into_raw_fd();
    // SAFETY: Valid open writable fd.
    let tif = unsafe { TIFFFdOpen(raw_fd, c"fd_cleanup.tif".as_ptr(), c"w".as_ptr()) };
    assert!(!tif.is_null());
    // SAFETY: Valid `tif`.
    unsafe {
        assert_eq!(TIFFFileno(tif), raw_fd);
        assert!(TIFFGetReadProc(tif).is_some());
        assert!(TIFFGetWriteProc(tif).is_some());
        assert!(TIFFGetSeekProc(tif).is_some());
        assert!(TIFFGetCloseProc(tif).is_some());
        assert!(TIFFGetSizeProc(tif).is_some());
        assert!(TIFFGetMapFileProc(tif).is_some());
        assert!(TIFFGetUnmapFileProc(tif).is_some());
    }

    set_tag(tif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![2]));
    set_tag(tif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2]));
    set_tag(tif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
    set_tag(tif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]));
    set_tag(tif, TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_NONE]));
    set_tag(tif, TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_MINISBLACK]));
    set_tag(tif, TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2]));
    let row0 = [10u8, 20u8];
    let row1 = [30u8, 40u8];
    // SAFETY: Valid `tif` and scanline pointers.
    unsafe {
        assert_eq!(TIFFWriteScanline(tif, row0.as_ptr() as *mut c_void, 0, 0), 1);
        assert_eq!(TIFFWriteScanline(tif, row1.as_ptr() as *mut c_void, 1, 0), 1);
        TIFFCleanup(tif);
    }

    // `raw_fd` MUST still be open and readable!
    // SAFETY: `TIFFCleanup` leaves `raw_fd` open.
    let mut check_file = unsafe { File::from_raw_fd(raw_fd) };
    check_file.seek(SeekFrom::Start(0)).expect("seek still works");
    let mut magic = [0u8; 4];
    check_file.read_exact(&mut magic).expect("read header");
    assert!(magic[0] == b'I' || magic[0] == b'M');
    drop(check_file);

    // 5. `TIFFOpen` read/append + BigTIFF + big endian + `TIFFClose` path.
    let real_tmp = TempFileGuard::new("real_open");
    let c_real = real_tmp.c_path();
    // SAFETY: Valid path and BigTIFF big-endian mode.
    let wtif = unsafe { TIFFOpen(c_real.as_ptr(), c"wb8".as_ptr()) };
    assert!(!wtif.is_null());
    // SAFETY: Valid `wtif`.
    unsafe {
        assert_eq!(TIFFIsBigTIFF(wtif), 1);
        assert_eq!(TIFFIsBigEndian(wtif), 1);
        assert_eq!(TIFFGetMode(wtif), 2);
    }
    set_tag(wtif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![2]));
    set_tag(wtif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2]));
    set_tag(wtif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
    set_tag(wtif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]));
    set_tag(wtif, TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2]));
    assert_eq!(
        // SAFETY: Valid `wtif`.
        unsafe { TIFFWriteEncodedStrip(wtif, 0, [1u8, 2, 3, 4].as_ptr() as *mut c_void, 4) },
        4
    );
    // SAFETY: `TIFFClose` flushes directory and closes fd cleanly.
    unsafe { TIFFClose(wtif) };

    // Reopen `"r+"` and `"a"` to verify mode handling.
    // SAFETY: Valid readable file.
    let rwtif = unsafe { TIFFOpen(c_real.as_ptr(), c"r+".as_ptr()) };
    assert!(!rwtif.is_null());
    // SAFETY: Valid `rwtif`.
    assert_eq!(unsafe { TIFFIsBigTIFF(rwtif) }, 1);
    // SAFETY: Valid `rwtif`.
    unsafe { TIFFClose(rwtif) };

    // SAFETY: Valid append mode on existing file.
    let atif = unsafe { TIFFOpen(c_real.as_ptr(), c"a".as_ptr()) };
    assert!(!atif.is_null());
    // SAFETY: Valid `atif`.
    unsafe { TIFFClose(atif) };

    // SAFETY: Free open options.
    unsafe { TIFFOpenOptionsFree(opts) };
}

#[test]
fn test_client_open_errors_cleanup_vs_close_and_accessors() {
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let state = Mutex::new(MemClientState {
        data: Vec::new(),
        pos: 0,
        close_calls: 0,
    });
    let state_ptr = (&raw const state) as ThandleT;

    // Null procs -> fail cleanly without calling `mem_close`.
    // SAFETY: Testing missing client procs.
    unsafe {
        assert!(TIFFClientOpen(
            c"x".as_ptr(),
            c"w".as_ptr(),
            state_ptr,
            None,
            Some(mem_write),
            Some(mem_seek),
            Some(mem_close),
            Some(mem_size),
            None,
            None,
        )
        .is_null());
        assert!(TIFFClientOpen(
            c"x".as_ptr(),
            c"r".as_ptr(),
            state_ptr,
            Some(mem_read),
            Some(mem_write),
            Some(mem_seek),
            Some(mem_close),
            Some(mem_size),
            None,
            None,
        )
        .is_null());
        assert!(TIFFClientOpen(
            null(),
            c"w".as_ptr(),
            state_ptr,
            Some(mem_read),
            Some(mem_write),
            Some(mem_seek),
            Some(mem_close),
            Some(mem_size),
            None,
            None,
        )
        .is_null());
        assert!(TIFFClientOpen(
            c"x".as_ptr(),
            null(),
            state_ptr,
            Some(mem_read),
            Some(mem_write),
            Some(mem_seek),
            Some(mem_close),
            Some(mem_size),
            None,
            None,
        )
        .is_null());
        assert!(TIFFClientOpen(
            c"x".as_ptr(),
            c"invalid".as_ptr(),
            state_ptr,
            Some(mem_read),
            Some(mem_write),
            Some(mem_seek),
            Some(mem_close),
            Some(mem_size),
            None,
            None,
        )
        .is_null());
    }
    assert_eq!(state.lock().expect("lock").close_calls, 0);

    // Open writable client handle, test accessors & mutators, then `TIFFCleanup` skips `closeproc`.
    let tif = open_mem_client(&state, c"wl");
    assert!(!tif.is_null());
    // SAFETY: Valid `tif`.
    unsafe {
        assert_eq!(
            CStr::from_ptr(TIFFFileName(tif)).to_str().expect("utf8"),
            "mem_io.tif"
        );
        let old_name = TIFFSetFileName(tif, c"renamed.tif".as_ptr());
        assert_eq!(
            CStr::from_ptr(old_name).to_str().expect("utf8"),
            "mem_io.tif"
        );
        assert_eq!(
            CStr::from_ptr(TIFFFileName(tif)).to_str().expect("utf8"),
            "renamed.tif"
        );
        assert_eq!(TIFFFileno(tif), 0);
        assert_eq!(TIFFSetFileno(tif, 42), 0);
        assert_eq!(TIFFFileno(tif), 42);
        assert_eq!(TIFFClientdata(tif), state_ptr);
        let dummy_cd = 0x1234_usize as ThandleT;
        assert_eq!(TIFFSetClientdata(tif, dummy_cd), state_ptr);
        assert_eq!(TIFFClientdata(tif), dummy_cd);
        assert_eq!(TIFFSetClientdata(tif, state_ptr), dummy_cd);

        let info_val = 0xDEAD_BEEF_usize as *mut c_void;
        TIFFSetClientInfo(tif, info_val, c"custom_key".as_ptr());
        assert_eq!(TIFFGetClientInfo(tif, c"custom_key".as_ptr()), info_val);
        let info_val2 = 0xCAFE_BABE_usize as *mut c_void;
        TIFFSetClientInfo(tif, info_val2, c"custom_key".as_ptr());
        assert_eq!(TIFFGetClientInfo(tif, c"custom_key".as_ptr()), info_val2);
        assert!(TIFFGetClientInfo(tif, c"missing_key".as_ptr()).is_null());
        assert!(TIFFGetClientInfo(tif, null()).is_null());
        TIFFSetClientInfo(tif, info_val, null());

        assert_eq!(TIFFGetMode(tif), 2);
        assert_eq!(TIFFSetMode(tif, 0), 2);
        assert_eq!(TIFFSetMode(tif, 2), 0);
    }

    set_tag(tif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![2]));
    set_tag(tif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![1]));
    set_tag(tif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
    set_tag(tif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]));
    set_tag(tif, TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![1]));
    assert_eq!(
        // SAFETY: Valid `tif`.
        unsafe { TIFFWriteEncodedStrip(tif, 0, [9u8, 8].as_ptr() as *mut c_void, 2) },
        2
    );
    // Explicit `TIFFFlush` on writable handle succeeds (`Ok(()) => 1`).
    // SAFETY: Valid writable `tif`.
    assert_eq!(unsafe { TIFFFlush(tif) }, 1);
    // SAFETY: `TIFFCleanup` must flush directory & NOT call `mem_close`.
    unsafe { TIFFCleanup(tif) };
    assert_eq!(state.lock().expect("lock").close_calls, 0);

    // Reopen read-only and verify `TIFFClose` DOES call `mem_close` once.
    state.lock().expect("lock").pos = 0;
    let rtif = open_mem_client(&state, c"r");
    assert!(!rtif.is_null());
    let mut out = [0u8; 2];
    // SAFETY: Valid `rtif` and `out`.
    unsafe {
        assert_eq!(TIFFFlush(rtif), 1);
        assert_eq!(TIFFReadEncodedStrip(rtif, 0, out.as_mut_ptr() as *mut c_void, -1), 2);
        assert_eq!(out, [9, 8]);
        TIFFClose(rtif);
    }
    assert_eq!(state.lock().expect("lock").close_calls, 1);
}

#[test]
fn test_striped_io_partial_reads_scanlines_user_buffer_and_geometry() {
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let state = Mutex::new(MemClientState {
        data: Vec::new(),
        pos: 0,
        close_calls: 0,
    });
    let wtif = open_mem_client(&state, c"w");
    assert!(!wtif.is_null());

    // Configure 4x5 8-bit grayscale with RowsPerStrip = 3 -> strip 0 has 3 rows (12B), strip 1 has 2 rows (8B).
    set_tag(wtif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4]));
    set_tag(wtif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![5]));
    set_tag(wtif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
    set_tag(wtif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]));
    set_tag(wtif, TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_NONE]));
    set_tag(wtif, TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_MINISBLACK]));
    set_tag(wtif, TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![3]));

    // SAFETY: Valid `wtif`.
    unsafe {
        assert_eq!(TIFFIsTiled(wtif), 0);
        assert_eq!(TIFFIsMSB2LSB(wtif), 1);
        assert_eq!(TIFFIsUpSampled(wtif), 0);
        assert_eq!(TIFFScanlineSize64(wtif), 4);
        assert_eq!(TIFFScanlineSize(wtif), 4);
        assert_eq!(TIFFRasterScanlineSize64(wtif), 4);
        assert_eq!(TIFFRasterScanlineSize(wtif), 4);
        assert_eq!(TIFFStripSize64(wtif), 12);
        assert_eq!(TIFFStripSize(wtif), 12);
        assert_eq!(TIFFVStripSize64(wtif, 0), 0);
        assert_eq!(TIFFVStripSize64(wtif, 2), 8);
        assert_eq!(TIFFVStripSize(wtif, 2), 8);
        assert_eq!(TIFFNumberOfStrips(wtif), 2);
        assert_eq!(TIFFComputeStrip(wtif, 4, 0), 1);
        assert_eq!(TIFFDefaultStripSize(wtif, 0), 2048);
        assert_eq!(TIFFGetMaxCompressionRatio(wtif), 1);
        assert_eq!(TIFFWriteBufferSetup(wtif, null_mut(), -1), 1);
    }

    // Write scanlines via `TIFFWriteScanline`, flush with `TIFFFlushData`, rewrite dir via `TIFFSetWriteOffset`/`TIFFWriteDirectory`.
    for row in 0..5u32 {
        let line = [row as u8 + 10; 4];
        assert_eq!(
            // SAFETY: Valid `wtif` and `line`.
            unsafe { TIFFWriteScanline(wtif, line.as_ptr() as *mut c_void, row, 0) },
            1
        );
        // SAFETY: Valid `wtif`.
        assert_eq!(unsafe { TIFFCurrentRow(wtif) }, row + 1);
    }
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFFlushData(wtif) }, 1);
    // Write a second IFD with LZW + FillOrder=LSB2MSB + custom write offset to test compressed strips & user buffer.
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFWriteDirectory(wtif) }, 1);

    set_tag(wtif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4]));
    set_tag(wtif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2]));
    set_tag(wtif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
    set_tag(wtif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]));
    set_tag(wtif, TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW]));
    set_tag(wtif, TIFFTAG_FILLORDER, TagValue::Short(vec![FILLORDER_LSB2MSB]));
    set_tag(wtif, TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2]));
    // SAFETY: Valid `wtif`.
    unsafe { TIFFSetWriteOffset(wtif, 0) };
    let lzw_pixels = [1u8, 2, 3, 4, 5, 6, 7, 8];
    assert_eq!(
        // SAFETY: Valid `wtif`.
        unsafe { TIFFWriteEncodedStrip(wtif, 0, lzw_pixels.as_ptr() as *mut c_void, 8) },
        8
    );
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFCurrentStrip(wtif) }, 0);

    // Also add third IFD for `TIFFWriteRawStrip`.
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFWriteDirectory(wtif) }, 1);
    set_tag(wtif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4]));
    set_tag(wtif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2]));
    set_tag(wtif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
    set_tag(wtif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]));
    set_tag(wtif, TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2]));
    let raw_bytes = [0xAAu8; 8];
    assert_eq!(
        // SAFETY: Valid `wtif`.
        unsafe { TIFFWriteRawStrip(wtif, 0, raw_bytes.as_ptr() as *mut c_void, 8) },
        8
    );
    // SAFETY: Valid `wtif`.
    unsafe { TIFFClose(wtif) };

    // Read back all 3 directories.
    state.lock().expect("lock").pos = 0;
    let rtif = open_mem_client(&state, c"r");
    assert!(!rtif.is_null());

    // Directory 0: Scanlines + full & partial EncodedStrip & RawStrip.
    // SAFETY: Valid `rtif`.
    assert_eq!(unsafe { TIFFReadBufferSetup(rtif, null_mut(), 1024) }, 1);
    let mut line_out = [0u8; 4];
    for row in 0..5u32 {
        assert_eq!(
            // SAFETY: Valid `rtif`.
            unsafe { TIFFReadScanline(rtif, line_out.as_mut_ptr() as *mut c_void, row, 0) },
            1
        );
        assert_eq!(line_out, [row as u8 + 10; 4]);
    }
    // Strip 0 partial read (size = 5 < 12) and full read (size = -1).
    let mut partial = [0u8; 5];
    assert_eq!(
        // SAFETY: Valid `rtif`.
        unsafe { TIFFReadEncodedStrip(rtif, 0, partial.as_mut_ptr() as *mut c_void, 5) },
        5
    );
    assert_eq!(partial, [10, 10, 10, 10, 11]);
    // Strip 1 shorter final strip (size = -1 -> 8 bytes, NOT nominal 12!).
    let mut strip1 = [0u8; 8];
    assert_eq!(
        // SAFETY: Valid `rtif`.
        unsafe { TIFFReadEncodedStrip(rtif, 1, strip1.as_mut_ptr() as *mut c_void, -1) },
        8
    );
    assert_eq!(strip1, [13, 13, 13, 13, 14, 14, 14, 14]);
    // `TIFFRawStripSize` & partial/full `TIFFReadRawStrip`.
    // SAFETY: Valid `rtif`.
    unsafe {
        assert_eq!(TIFFRawStripSize64(rtif, 1), 8);
        assert_eq!(TIFFRawStripSize(rtif, 1), 8);
        assert_eq!(TIFFRawStripSize64(rtif, 99), u64::MAX);
        assert_eq!(TIFFRawStripSize(rtif, 99), -1);
    }
    let mut raw_part = [0u8; 3];
    assert_eq!(
        // SAFETY: Valid `rtif`.
        unsafe { TIFFReadRawStrip(rtif, 1, raw_part.as_mut_ptr() as *mut c_void, 3) },
        3
    );
    assert_eq!(raw_part, [13, 13, 13]);
    let mut raw_full = [0u8; 8];
    assert_eq!(
        // SAFETY: Valid `rtif`.
        unsafe { TIFFReadRawStrip(rtif, 1, raw_full.as_mut_ptr() as *mut c_void, -1) },
        8
    );
    assert_eq!(raw_full, [13, 13, 13, 13, 14, 14, 14, 14]);

    // Directory 1: LZW + LSB2MSB -> test `TIFFIsMSB2LSB`, `TIFFReadFromUserBuffer`.
    // SAFETY: Valid `rtif`.
    assert_eq!(unsafe { TIFFReadDirectory(rtif) }, 1);
    // SAFETY: Valid `rtif`.
    assert_eq!(unsafe { TIFFIsMSB2LSB(rtif) }, 0);
    // SAFETY: Valid `rtif`.
    let raw_sz = unsafe { TIFFRawStripSize(rtif, 0) } as usize;
    let mut comp_buf = vec![0u8; raw_sz];
    assert_eq!(
        // SAFETY: Valid `rtif` and `comp_buf`.
        unsafe { TIFFReadRawStrip(rtif, 0, comp_buf.as_mut_ptr() as *mut c_void, -1) },
        raw_sz as TmsizeT
    );
    let comp_orig = comp_buf.clone();
    let mut decoded = [0u8; 8];
    assert_eq!(
        // SAFETY: Valid `rtif`, `comp_buf`, `decoded`.
        unsafe {
            TIFFReadFromUserBuffer(
                rtif,
                0,
                comp_buf.as_mut_ptr() as *mut c_void,
                raw_sz as TmsizeT,
                decoded.as_mut_ptr() as *mut c_void,
                8,
            )
        },
        1
    );
    assert_eq!(decoded, lzw_pixels);
    // `TIFFReadFromUserBuffer` must restore `inbuf` LSB2MSB bits!
    assert_eq!(comp_buf, comp_orig);

    // Directory 2: Raw strip verification.
    // SAFETY: Valid `rtif`.
    assert_eq!(unsafe { TIFFReadDirectory(rtif) }, 1);
    let mut raw2 = [0u8; 8];
    assert_eq!(
        // SAFETY: Valid `rtif`.
        unsafe { TIFFReadRawStrip(rtif, 0, raw2.as_mut_ptr() as *mut c_void, -1) },
        8
    );
    assert_eq!(raw2, raw_bytes);

    // SAFETY: Close `rtif`.
    unsafe { TIFFClose(rtif) };
}

#[test]
fn test_tiled_io_geometry_partial_reads_and_error_bounds() {
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let state = Mutex::new(MemClientState {
        data: Vec::new(),
        pos: 0,
        close_calls: 0,
    });
    let wtif = open_mem_client(&state, c"w");
    assert!(!wtif.is_null());

    // 32x32x1, 16x16 tiles (4 tiles total, 256 bytes per tile).
    set_tag(wtif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32]));
    set_tag(wtif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![32]));
    set_tag(wtif, TIFFTAG_IMAGEDEPTH, TagValue::Long(vec![1]));
    set_tag(wtif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
    set_tag(wtif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]));
    set_tag(wtif, TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_NONE]));
    set_tag(wtif, TIFFTAG_TILEWIDTH, TagValue::Long(vec![16]));
    set_tag(wtif, TIFFTAG_TILELENGTH, TagValue::Long(vec![16]));
    set_tag(wtif, TIFFTAG_TILEDEPTH, TagValue::Long(vec![1]));

    let (mut tw, mut th) = (0u32, 0u32);
    // SAFETY: Valid `wtif` and `tw`/`th`.
    unsafe {
        assert_eq!(TIFFIsTiled(wtif), 1);
        assert_eq!(TIFFTileRowSize64(wtif), 16);
        assert_eq!(TIFFTileRowSize(wtif), 16);
        assert_eq!(TIFFTileSize64(wtif), 256);
        assert_eq!(TIFFTileSize(wtif), 256);
        assert_eq!(TIFFVTileSize64(wtif, 0), 0);
        assert_eq!(TIFFVTileSize64(wtif, 4), 64);
        assert_eq!(TIFFVTileSize(wtif, 4), 64);
        assert_eq!(TIFFNumberOfTiles(wtif), 4);
        assert_eq!(TIFFComputeTile(wtif, 16, 16, 0, 0), 3);
        assert_eq!(TIFFCheckTile(wtif, 31, 31, 0, 0), 1);
        assert_eq!(TIFFCheckTile(wtif, 32, 0, 0, 0), 0);
        TIFFDefaultTileSize(wtif, &raw mut tw, &raw mut th);
        assert!(tw > 0 && th > 0);
    }

    // Tile 0 via `TIFFWriteTile`, tile 1 via `TIFFWriteEncodedTile(..., -1)`, tile 2 via `TIFFWriteRawTile`.
    let t0 = vec![0x11u8; 256];
    let t1 = vec![0x22u8; 256];
    let t2 = vec![0x33u8; 256];
    let t3 = vec![0x44u8; 256];
    // SAFETY: Valid `wtif` and tile buffers.
    unsafe {
        assert_eq!(TIFFWriteTile(wtif, t0.as_ptr() as *mut c_void, 0, 0, 0, 0), 256);
        assert_eq!(
            TIFFWriteEncodedTile(wtif, 1, t1.as_ptr() as *mut c_void, -1),
            256
        );
        assert_eq!(
            TIFFWriteRawTile(wtif, 2, t2.as_ptr() as *mut c_void, 256),
            256
        );
        assert_eq!(
            TIFFWriteEncodedTile(wtif, 3, t3.as_ptr() as *mut c_void, 256),
            256
        );
        // Zero byte count (`cc == 0`, `P0 #4`) must NOT read OOB past empty slice.
        let empty_tile = [0_u8; 0];
        let _ = TIFFWriteEncodedTile(wtif, 3, empty_tile.as_ptr().cast_mut().cast(), 0);
        assert_eq!(TIFFCurrentTile(wtif), 3);
    }

    // Compressed ZSTD second directory to test `TIFFGetMaxCompressionRatio` != 1.
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFWriteDirectory(wtif) }, 1);
    set_tag(wtif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16]));
    set_tag(wtif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16]));
    set_tag(wtif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
    set_tag(wtif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]));
    set_tag(
        wtif,
        TIFFTAG_COMPRESSION,
        TagValue::Short(vec![COMPRESSION_ADOBE_DEFLATE]),
    );
    // SAFETY: Valid `wtif` with Deflate codec configured -> returns positive compression ratio.
    assert!(unsafe { TIFFGetMaxCompressionRatio(wtif) } > 1);
    set_tag(wtif, TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_ZSTD]));
    set_tag(wtif, TIFFTAG_TILEWIDTH, TagValue::Long(vec![16]));
    set_tag(wtif, TIFFTAG_TILELENGTH, TagValue::Long(vec![16]));
    // SAFETY: Valid `wtif`.
    let _ = unsafe { TIFFGetMaxCompressionRatio(wtif) };
    assert_eq!(
        // SAFETY: Valid `wtif`.
        unsafe { TIFFWriteEncodedTile(wtif, 0, t0.as_ptr() as *mut c_void, 256) },
        256
    );
    // SAFETY: Valid `wtif`.
    unsafe { TIFFClose(wtif) };

    // Read tiles back and test partial/full reads.
    state.lock().expect("lock").pos = 0;
    let rtif = open_mem_client(&state, c"r");
    assert!(!rtif.is_null());

    let mut out_full = vec![0u8; 256];
    let mut out_partial = [0u8; 32];
    let mut out_raw_partial = [0u8; 10];
    let mut out_raw_full = vec![0u8; 256];
    // SAFETY: Valid `rtif` and tile output buffers.
    unsafe {
        assert_eq!(
            TIFFReadTile(rtif, out_full.as_mut_ptr() as *mut c_void, 0, 0, 0, 0),
            256
        );
        assert_eq!(out_full, t0);

        assert_eq!(
            TIFFReadEncodedTile(rtif, 1, out_partial.as_mut_ptr() as *mut c_void, 32),
            32
        );
        assert_eq!(out_partial, [0x22u8; 32]);

        assert_eq!(
            TIFFReadEncodedTile(rtif, 3, out_full.as_mut_ptr() as *mut c_void, -1),
            256
        );
        assert_eq!(out_full, t3);

        assert_eq!(
            TIFFReadRawTile(rtif, 2, out_raw_partial.as_mut_ptr() as *mut c_void, 10),
            10
        );
        assert_eq!(out_raw_partial, [0x33u8; 10]);

        assert_eq!(
            TIFFReadRawTile(rtif, 2, out_raw_full.as_mut_ptr() as *mut c_void, -1),
            256
        );
        assert_eq!(out_raw_full, t2);
        assert_eq!(TIFFCurrentTile(rtif), 2);
        // Write and out-of-range coordinate checks on read-only tiled handle.
        let tile_src = [0x11u8; 256];
        assert_eq!(
            TIFFWriteEncodedTile(rtif, 0, tile_src.as_ptr().cast_mut().cast(), 256),
            -1
        );
        assert_eq!(
            TIFFWriteTile(rtif, tile_src.as_ptr().cast_mut().cast(), 0, 0, 0, 0),
            -1
        );
        assert_eq!(
            TIFFReadTile(rtif, out_full.as_mut_ptr().cast(), 999, 999, 0, 0),
            -1
        );
    }

    // Error paths on tiled image (`ReadEncodedStrip` on tiled, out-of-range tile, etc.).
    let mut err_buf = [0xFFu8; 16];
    // SAFETY: Testing error paths.
    unsafe {
        assert_eq!(
            TIFFReadEncodedStrip(rtif, 0, err_buf.as_mut_ptr() as *mut c_void, 16),
            -1
        );
        assert_eq!(
            TIFFReadRawStrip(rtif, 0, err_buf.as_mut_ptr() as *mut c_void, 16),
            -1
        );
        assert_eq!(
            TIFFReadEncodedTile(rtif, 99, err_buf.as_mut_ptr() as *mut c_void, 16),
            -1
        );
        assert_eq!(
            TIFFReadRawTile(rtif, 99, err_buf.as_mut_ptr() as *mut c_void, 16),
            -1
        );
        assert_eq!(
            TIFFReadScanline(rtif, err_buf.as_mut_ptr() as *mut c_void, 0, 0),
            -1
        );
        assert_eq!(err_buf, [0u8; 16]);
        assert_eq!(
            TIFFWriteScanline(rtif, err_buf.as_ptr() as *mut c_void, 0, 0),
            -1
        );
        assert_eq!(TIFFComputeStrip(rtif, 0, 0), 0);
        assert_eq!(TIFFNumberOfStrips(rtif), 1);
    }

    // Open options buffer limit rejections.
    // SAFETY: Allocate options with tiny limit.
    let small_opts = unsafe { TIFFOpenOptionsAlloc() };
    // SAFETY: Valid `small_opts`.
    unsafe { TIFFOpenOptionsSetMaxSingleMemAlloc(small_opts, 16) };
    state.lock().expect("lock").pos = 0;
    // SAFETY: Valid callback setup with tiny memory limit.
    let lim_tif = unsafe {
        TIFFClientOpenExt(
            c"lim.tif".as_ptr(),
            c"r".as_ptr(),
            (&raw const state) as ThandleT,
            Some(mem_read),
            Some(mem_write),
            Some(mem_seek),
            Some(mem_close),
            Some(mem_size),
            None,
            None,
            small_opts,
        )
    };
    if !lim_tif.is_null() {
        // SAFETY: Valid `lim_tif`.
        unsafe {
            assert_eq!(TIFFReadBufferSetup(lim_tif, null_mut(), 1024), 0);
            assert_eq!(TIFFWriteBufferSetup(lim_tif, null_mut(), -1), 0);
            TIFFClose(lim_tif);
        }
    }
    // SAFETY: Free `small_opts` and close `rtif`.
    unsafe {
        TIFFOpenOptionsFree(small_opts);
        TIFFClose(rtif);
    }
}

#[test]
fn test_null_guards_and_invalid_arguments_all_io_ffi() {
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let dummy_byte = [0u8; 4];
    let mut out_byte = [0u8; 4];
    let mut u32_a = 0u32;
    let mut u32_b = 0u32;

    // Test every exported function with null handle (`tif == NULL`) and invalid buffers.
    // SAFETY: Null pointers are safe by contract across all FFI guards.
    unsafe {
        TIFFCleanup(null_mut());
        TIFFClose(null_mut());
        assert_eq!(TIFFFlush(null_mut()), 0);
        assert_eq!(TIFFFlushData(null_mut()), 0);
        TIFFSetWriteOffset(null_mut(), 0);
        assert!(TIFFFileName(null_mut()).is_null());
        assert!(TIFFSetFileName(null_mut(), c"x".as_ptr()).is_null());
        assert_eq!(TIFFFileno(null_mut()), -1);
        assert_eq!(TIFFSetFileno(null_mut(), 3), -1);
        assert!(TIFFClientdata(null_mut()).is_null());
        assert!(TIFFSetClientdata(null_mut(), null_mut()).is_null());
        assert!(TIFFGetClientInfo(null_mut(), c"k".as_ptr()).is_null());
        TIFFSetClientInfo(null_mut(), null_mut(), c"k".as_ptr());
        assert_eq!(TIFFGetMode(null_mut()), -1);
        assert_eq!(TIFFSetMode(null_mut(), 0), -1);
        assert!(TIFFGetReadProc(null_mut()).is_none());
        assert!(TIFFGetWriteProc(null_mut()).is_none());
        assert!(TIFFGetSeekProc(null_mut()).is_none());
        assert!(TIFFGetCloseProc(null_mut()).is_none());
        assert!(TIFFGetSizeProc(null_mut()).is_none());
        assert!(TIFFGetMapFileProc(null_mut()).is_none());
        assert!(TIFFGetUnmapFileProc(null_mut()).is_none());
        assert_eq!(TIFFIsTiled(null_mut()), 0);
        assert_eq!(TIFFIsByteSwapped(null_mut()), 0);
        assert_eq!(TIFFIsUpSampled(null_mut()), 0);
        assert_eq!(TIFFIsMSB2LSB(null_mut()), 0);
        assert_eq!(TIFFIsBigEndian(null_mut()), 0);
        assert_eq!(TIFFIsBigTIFF(null_mut()), 0);
        assert_eq!(TIFFCurrentRow(null_mut()), u32::MAX);
        assert_eq!(TIFFCurrentStrip(null_mut()), u32::MAX);
        assert_eq!(TIFFCurrentTile(null_mut()), u32::MAX);
        assert_eq!(TIFFScanlineSize64(null_mut()), 0);
        assert_eq!(TIFFScanlineSize(null_mut()), 0);
        assert_eq!(TIFFRasterScanlineSize64(null_mut()), 0);
        assert_eq!(TIFFRasterScanlineSize(null_mut()), 0);
        assert_eq!(TIFFStripSize64(null_mut()), 0);
        assert_eq!(TIFFStripSize(null_mut()), 0);
        assert_eq!(TIFFVStripSize64(null_mut(), 1), 0);
        assert_eq!(TIFFVStripSize(null_mut(), 1), 0);
        assert_eq!(TIFFRawStripSize64(null_mut(), 0), u64::MAX);
        assert_eq!(TIFFRawStripSize(null_mut(), 0), -1);
        assert_eq!(TIFFTileRowSize64(null_mut()), 0);
        assert_eq!(TIFFTileRowSize(null_mut()), 0);
        assert_eq!(TIFFTileSize64(null_mut()), 0);
        assert_eq!(TIFFTileSize(null_mut()), 0);
        assert_eq!(TIFFVTileSize64(null_mut(), 1), 0);
        assert_eq!(TIFFVTileSize(null_mut(), 1), 0);
        assert_eq!(TIFFDefaultStripSize(null_mut(), 1), 0);
        TIFFDefaultTileSize(null_mut(), &raw mut u32_a, &raw mut u32_b);
        TIFFDefaultTileSize(null_mut(), null_mut(), null_mut());
        assert_eq!(TIFFComputeStrip(null_mut(), 0, 0), 0);
        assert_eq!(TIFFNumberOfStrips(null_mut()), 0);
        assert_eq!(TIFFComputeTile(null_mut(), 0, 0, 0, 0), 0);
        assert_eq!(TIFFCheckTile(null_mut(), 0, 0, 0, 0), 0);
        assert_eq!(TIFFNumberOfTiles(null_mut()), 0);
        assert_eq!(TIFFReadBufferSetup(null_mut(), null_mut(), 1), 0);
        assert_eq!(TIFFWriteBufferSetup(null_mut(), null_mut(), 1), 0);
        assert_eq!(TIFFReadScanline(null_mut(), null_mut(), 0, 0), -1);
        assert_eq!(TIFFWriteScanline(null_mut(), null_mut(), 0, 0), -1);
        assert_eq!(TIFFReadEncodedStrip(null_mut(), 0, null_mut(), -1), -1);
        assert_eq!(TIFFReadRawStrip(null_mut(), 0, null_mut(), -1), -1);
        assert_eq!(TIFFWriteEncodedStrip(null_mut(), 0, null_mut(), 0), -1);
        assert_eq!(TIFFWriteRawStrip(null_mut(), 0, null_mut(), 0), -1);
        assert_eq!(TIFFReadEncodedTile(null_mut(), 0, null_mut(), -1), -1);
        assert_eq!(TIFFReadRawTile(null_mut(), 0, null_mut(), -1), -1);
        assert_eq!(TIFFWriteEncodedTile(null_mut(), 0, null_mut(), 0), -1);
        assert_eq!(TIFFWriteRawTile(null_mut(), 0, null_mut(), 0), -1);
        assert_eq!(TIFFReadTile(null_mut(), null_mut(), 0, 0, 0, 0), -1);
        assert_eq!(TIFFWriteTile(null_mut(), null_mut(), 0, 0, 0, 0), -1);
        assert_eq!(TIFFReadFromUserBuffer(null_mut(), 0, null_mut(), 0, null_mut(), 0), 0);
        assert_eq!(TIFFGetMaxCompressionRatio(null_mut()), 0);
    }

    // Exercise POSIX helper edge cases directly (`fd < 0`, `whence` out of range, `size == 0`).
    // SAFETY: Invalid fds/args intentionally tested.
    unsafe {
        assert_eq!(c_dummy_map_proc(null_mut(), null_mut(), null_mut()), 0);
        c_dummy_unmap_proc(null_mut(), null_mut(), 0);
        let bad_fd = (-1_isize) as ThandleT;
        assert_eq!(c_posix_read_proc(bad_fd, out_byte.as_mut_ptr().cast(), 4), -1);
        assert_eq!(c_posix_write_proc(bad_fd, dummy_byte.as_ptr().cast_mut().cast(), 4), -1);
        assert_eq!(c_posix_seek_proc(bad_fd, 0, 0), u64::MAX);
        assert_eq!(c_posix_close_proc(bad_fd), -1);
        assert_eq!(c_posix_size_proc(bad_fd), u64::MAX);
        let ok_fd_zero = 0_isize as ThandleT;
        assert_eq!(c_posix_read_proc(ok_fd_zero, out_byte.as_mut_ptr().cast(), 0), 0);
        assert_eq!(
            c_posix_write_proc(ok_fd_zero, dummy_byte.as_ptr().cast_mut().cast(), 0),
            0
        );
        assert_eq!(c_posix_seek_proc(ok_fd_zero, 0, 99), u64::MAX);
    }

    // Exercise separate planar config strip/tile geometry & invalid buffer args on a valid handle.
    let state = Mutex::new(MemClientState {
        data: Vec::new(),
        pos: 0,
        close_calls: 0,
    });
    let tif = open_mem_client(&state, c"w");
    assert!(!tif.is_null());
    set_tag(tif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8]));
    set_tag(tif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8]));
    set_tag(tif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]));
    set_tag(tif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
    set_tag(tif, TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_SEPARATE]));
    set_tag(tif, TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![4]));

    // SAFETY: Valid `tif` with invalid buffer/size calls.
    unsafe {
        assert_eq!(TIFFNumberOfStrips(tif), 6);
        assert_eq!(TIFFComputeStrip(tif, 4, 2), 5);
        assert!(TIFFSetFileName(tif, null()).is_null());
        assert_eq!(TIFFReadBufferSetup(tif, null_mut(), 0), 0);
        assert_eq!(TIFFWriteBufferSetup(tif, null_mut(), -5), 0);
        assert_eq!(TIFFWriteBufferSetup(tif, out_byte.as_mut_ptr().cast(), 4), 1);
        assert_eq!(TIFFReadScanline(tif, null_mut(), 0, 0), -1);
        assert_eq!(TIFFWriteScanline(tif, null_mut(), 0, 0), -1);
        assert_eq!(TIFFReadEncodedStrip(tif, 0, null_mut(), 4), -1);
        assert_eq!(TIFFReadEncodedStrip(tif, 0, out_byte.as_mut_ptr().cast(), -2), -1);
        assert_eq!(TIFFReadRawStrip(tif, 0, out_byte.as_mut_ptr().cast(), 0), -1);
        assert_eq!(TIFFReadRawStrip(tif, 0, out_byte.as_mut_ptr().cast(), -2), -1);
        assert_eq!(TIFFWriteEncodedStrip(tif, 0, null_mut(), 4), -1);
        assert_eq!(TIFFWriteRawStrip(tif, 0, null_mut(), 4), -1);
        assert_eq!(TIFFReadEncodedTile(tif, 0, out_byte.as_mut_ptr().cast(), 4), -1);
        assert_eq!(TIFFWriteEncodedTile(tif, 0, null_mut(), 4), -1);
        assert_eq!(TIFFWriteRawTile(tif, 0, null_mut(), 4), -1);
        assert_eq!(TIFFReadTile(tif, null_mut(), 0, 0, 0, 0), -1);
        assert_eq!(TIFFWriteTile(tif, null_mut(), 0, 0, 0, 0), -1);
        assert_eq!(
            TIFFReadFromUserBuffer(tif, 0, null_mut(), 0, out_byte.as_mut_ptr().cast(), 4),
            0
        );
        TIFFDefaultTileSize(tif, null_mut(), &raw mut u32_b);

        // Clear pipeline and verify safe fallbacks.
        *(*tif).pipe.borrow_mut() = None;
        assert_eq!(TIFFFlush(tif), 0);
        assert_eq!(TIFFFlushData(tif), 0);
        TIFFSetWriteOffset(tif, 10);
        assert_eq!(TIFFIsTiled(tif), 0);
        assert_eq!(TIFFScanlineSize64(tif), 0);
        assert_eq!(TIFFDefaultStripSize(tif, 1), 0);
        TIFFDefaultTileSize(tif, &raw mut u32_a, &raw mut u32_b);
        assert_eq!(TIFFComputeStrip(tif, 0, 0), 0);
        assert_eq!(TIFFNumberOfStrips(tif), 0);
        assert_eq!(TIFFComputeTile(tif, 0, 0, 0, 0), 0);
        assert_eq!(TIFFCheckTile(tif, 0, 0, 0, 0), 0);
        assert_eq!(TIFFNumberOfTiles(tif), 0);
        assert_eq!(TIFFReadBufferSetup(tif, out_byte.as_mut_ptr().cast(), 4), 0);
        assert_eq!(TIFFWriteBufferSetup(tif, out_byte.as_mut_ptr().cast(), 4), 0);
        assert_eq!(TIFFRawStripSize64(tif, 0), u64::MAX);
        assert_eq!(TIFFReadScanline(tif, out_byte.as_mut_ptr().cast(), 0, 0), -1);
        assert_eq!(TIFFWriteScanline(tif, dummy_byte.as_ptr().cast_mut().cast(), 0, 0), -1);
        assert_eq!(TIFFReadEncodedStrip(tif, 0, out_byte.as_mut_ptr().cast(), 4), -1);
        assert_eq!(TIFFReadRawStrip(tif, 0, out_byte.as_mut_ptr().cast(), 4), -1);
        assert_eq!(TIFFWriteEncodedStrip(tif, 0, dummy_byte.as_ptr().cast_mut().cast(), 4), -1);
        assert_eq!(TIFFWriteRawStrip(tif, 0, dummy_byte.as_ptr().cast_mut().cast(), 4), -1);
        assert_eq!(TIFFReadEncodedTile(tif, 0, out_byte.as_mut_ptr().cast(), 4), -1);
        assert_eq!(TIFFWriteEncodedTile(tif, 0, dummy_byte.as_ptr().cast_mut().cast(), 4), -1);
        assert_eq!(TIFFWriteRawTile(tif, 0, dummy_byte.as_ptr().cast_mut().cast(), 4), -1);
        assert_eq!(TIFFReadTile(tif, out_byte.as_mut_ptr().cast(), 0, 0, 0, 0), -1);
        assert_eq!(TIFFWriteTile(tif, dummy_byte.as_ptr().cast_mut().cast(), 0, 0, 0, 0), -1);
        assert_eq!(
            TIFFReadFromUserBuffer(
                tif,
                0,
                out_byte.as_mut_ptr().cast(),
                4,
                out_byte.as_mut_ptr().cast(),
                4,
            ),
            0
        );
        assert_eq!(TIFFGetMaxCompressionRatio(tif), 0);
        TIFFClose(tif);
    }
    let _ = AtomicI32::new(0);
}

#[test]
fn test_pixarlog_overflow_flush_errors_ebadf_fd_and_strile_edge_cases() {
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);

    // 1. POSIX closed fd (`EBADF`) & `SEEK_CUR` exercise remaining `c_posix_*` paths.
    let seek_tmp = TempFileGuard::new("posix_seek_cur");
    let mut f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&seek_tmp.0)
        .expect("create");
    f.write_all(b"abcdef").expect("write");
    let raw_fd = f.into_raw_fd();
    let fd_h = (raw_fd as isize) as ThandleT;
    let mut buf4 = [0u8; 4];
    // SAFETY: `raw_fd` is valid open fd; `whence == 1` tests `SEEK_CUR`.
    unsafe {
        assert_eq!(c_posix_seek_proc(fd_h, 2, 0), 2);
        assert_eq!(c_posix_seek_proc(fd_h, 1, 1), 3);
        assert_eq!(c_posix_read_proc(fd_h, buf4.as_mut_ptr().cast(), 3), 3);
        assert_eq!(&buf4[..3], b"def");
        assert_eq!(c_posix_close_proc(fd_h), 0);
        // `raw_fd` is now closed (`EBADF`), exercising read/write error returns.
        assert_eq!(c_posix_read_proc(fd_h, buf4.as_mut_ptr().cast(), 3), -1);
        assert_eq!(
            c_posix_write_proc(fd_h, b"xyz".as_ptr().cast_mut().cast(), 3),
            -1
        );
    }

    // 2. Inject write error on flush -> tests `TIFFFlush`, `TIFFFlushData`, `TIFFClose` errors,
    // plus `TIFFSetFileName`/`TIFFSetClientdata` while `pipe` is mutably borrowed.
    struct FailFlushState {
        data: Vec<u8>,
        pos: u64,
        fail_writes: bool,
    }
    unsafe extern "C-unwind" fn ff_read(cd: ThandleT, buf: *mut c_void, sz: TmsizeT) -> TmsizeT {
        // SAFETY: Valid `Mutex<FailFlushState>`.
        let m = unsafe { &*(cd as *const Mutex<FailFlushState>) };
        let mut s = m.lock().expect("lock");
        let st = s.pos as usize;
        if st >= s.data.len() {
            return 0;
        }
        let n = (s.data.len() - st).min(sz as usize);
        // SAFETY: Valid caller buffer.
        unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), n) }
            .copy_from_slice(&s.data[st..st + n]);
        s.pos += n as u64;
        n as TmsizeT
    }
    unsafe extern "C-unwind" fn ff_write(cd: ThandleT, buf: *mut c_void, sz: TmsizeT) -> TmsizeT {
        // SAFETY: Valid `Mutex<FailFlushState>`.
        let m = unsafe { &*(cd as *const Mutex<FailFlushState>) };
        let mut s = m.lock().expect("lock");
        if s.fail_writes {
            return -1;
        }
        let st = s.pos as usize;
        let n = sz as usize;
        if st + n > s.data.len() {
            s.data.resize(st + n, 0);
        }
        // SAFETY: Valid caller buffer.
        let src = unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), n) };
        s.data[st..st + n].copy_from_slice(src);
        s.pos = (st + n) as u64;
        sz
    }
    unsafe extern "C-unwind" fn ff_seek(cd: ThandleT, off: ToffT, whence: c_int) -> ToffT {
        // SAFETY: Valid `Mutex<FailFlushState>`.
        let m = unsafe { &*(cd as *const Mutex<FailFlushState>) };
        let mut s = m.lock().expect("lock");
        let base: i128 = match whence {
            0 => 0,
            1 => s.pos as i128,
            _ => s.data.len() as i128,
        };
        s.pos = (base + i128::from(off as i64)).max(0) as u64;
        s.pos
    }
    unsafe extern "C-unwind" fn ff_close(_: ThandleT) -> c_int {
        0
    }
    unsafe extern "C-unwind" fn ff_size(cd: ThandleT) -> ToffT {
        // SAFETY: Valid `Mutex<FailFlushState>`.
        unsafe { &*(cd as *const Mutex<FailFlushState>) }
            .lock()
            .expect("lock")
            .data
            .len() as ToffT
    }

    let ff_state = Mutex::new(FailFlushState {
        data: Vec::new(),
        pos: 0,
        fail_writes: false,
    });
    // SAFETY: Valid callback table.
    let ftif = unsafe {
        TIFFClientOpen(
            c"ff.tif".as_ptr(),
            c"w".as_ptr(),
            (&raw const ff_state) as ThandleT,
            Some(ff_read),
            Some(ff_write),
            Some(ff_seek),
            Some(ff_close),
            Some(ff_size),
            None,
            None,
        )
    };
    assert!(!ftif.is_null());
    set_tag(ftif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4]));
    set_tag(ftif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2]));
    set_tag(ftif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
    set_tag(ftif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]));
    set_tag(ftif, TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2]));
    // Test `TIFFSetFileName` & `TIFFSetClientdata` and re-entrancy checks while `pipe` is borrowed.
    {
        // SAFETY: Valid `ftif`.
        let _guard = unsafe { &*ftif }.pipe.borrow_mut();
        // SAFETY: Valid `ftif`.
        unsafe {
            assert!(!TIFFSetFileName(ftif, c"held.tif".as_ptr()).is_null());
            let cd = (&raw const ff_state) as ThandleT;
            assert_eq!(TIFFSetClientdata(ftif, cd), cd);
            assert_eq!(TIFFFlush(ftif), 0);
            assert_eq!(TIFFScanlineSize(ftif), 0);
        }
    }
    assert_eq!(
        // SAFETY: Valid `ftif`.
        unsafe { TIFFWriteScanline(ftif, [1u8; 4].as_ptr() as *mut c_void, 0, 0) },
        1
    );
    ff_state.lock().expect("lock").fail_writes = true;
    // SAFETY: Write failures exercise `TIFFFlushData`, `TIFFFlush`, and `TIFFClose` error paths.
    unsafe {
        assert_eq!(TIFFFlushData(ftif), 0);
        // Re-dirty scanline for `TIFFFlush` / `TIFFClose` failure path.
        assert_eq!(TIFFWriteScanline(ftif, [2u8; 4].as_ptr() as *mut c_void, 0, 0), 1);
        assert_eq!(TIFFFlush(ftif), 0);
        assert_eq!(TIFFWriteScanline(ftif, [3u8; 4].as_ptr() as *mut c_void, 0, 0), 1);
        TIFFClose(ftif);
    }

    // 3. `MaxSingleMemAlloc = 4096` triggers `TIFFReadBufferSetup` & `TIFFWriteBufferSetup` limits.
    let mem_state = Mutex::new(MemClientState {
        data: Vec::new(),
        pos: 0,
        close_calls: 0,
    });
    // SAFETY: Allocates open options.
    let cap_opts = unsafe { TIFFOpenOptionsAlloc() };
    // SAFETY: Valid `cap_opts`.
    unsafe { TIFFOpenOptionsSetMaxSingleMemAlloc(cap_opts, 4096) };
    // SAFETY: Valid callbacks and options.
    let ctif = unsafe {
        TIFFClientOpenExt(
            c"cap.tif".as_ptr(),
            c"w".as_ptr(),
            (&raw const mem_state) as ThandleT,
            Some(mem_read),
            Some(mem_write),
            Some(mem_seek),
            Some(mem_close),
            Some(mem_size),
            None,
            None,
            cap_opts,
        )
    };
    assert!(!ctif.is_null());
    set_tag(ctif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4]));
    set_tag(ctif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4]));
    set_tag(ctif, TIFFTAG_TILEWIDTH, TagValue::Long(vec![4]));
    set_tag(ctif, TIFFTAG_TILELENGTH, TagValue::Long(vec![4]));
    // SAFETY: Valid `ctif`.
    unsafe {
        assert_eq!(TIFFReadBufferSetup(ctif, null_mut(), 8192), 0);
        assert_eq!(TIFFWriteBufferSetup(ctif, null_mut(), -1), 0);
        TIFFClose(ctif);
        TIFFOpenOptionsFree(cap_opts);
    }

    // 4. PixarLog (`UserChunkLayout`) custom sizes, overflow (`size64_to_ssize` Err), default RPS
    // (`RowsPerStrip` unset == `u32::MAX`), and zero-width geometry errors.
    let g_state = Mutex::new(MemClientState {
        data: Vec::new(),
        pos: 0,
        close_calls: 0,
    });
    let gtif = open_mem_client(&g_state, c"w");
    assert!(!gtif.is_null());
    set_tag(gtif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4]));
    set_tag(gtif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4]));
    set_tag(gtif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]));
    set_tag(gtif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
    set_tag(
        gtif,
        TIFFTAG_COMPRESSION,
        TagValue::Short(vec![COMPRESSION_PIXARLOG]),
    );
    // `PIXARLOGDATAFMT_16BIT = 2` produces `eff_scan != base_scan` & `eff_tile != base_tile`.
    set_tag(gtif, TIFFTAG_PIXARLOGDATAFMT, TagValue::Short(vec![2]));
    // SAFETY: Valid `gtif`.
    unsafe {
        assert_eq!(TIFFVStripSize64(gtif, 2), 48);
        assert_eq!(TIFFScanlineSize(gtif), 24);
    }
    set_tag(gtif, TIFFTAG_TILEWIDTH, TagValue::Long(vec![4]));
    set_tag(gtif, TIFFTAG_TILELENGTH, TagValue::Long(vec![4]));
    // SAFETY: Valid `gtif`.
    unsafe {
        assert_eq!(TIFFTileRowSize64(gtif), 24);
        assert_eq!(TIFFVTileSize64(gtif, 2), 48);
    }

    // Overflow `i64::MAX` via huge width/nrows (`width = 1_000_000_000, bps = 32, spp = 4` -> 16GB/row).
    // SAFETY: Valid `gtif`.
    assert_eq!(unsafe { TIFFCreateDirectory(gtif) }, 0);
    set_tag(gtif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![1_000_000_000]));
    set_tag(gtif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![10]));
    set_tag(gtif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![4]));
    set_tag(gtif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![32]));
    // SAFETY: Valid `gtif`; `600_000_000 * 16_000_000_000 = 9.6e18` fits `u64` and overflows `i64`.
    assert_eq!(unsafe { TIFFVStripSize(gtif, 600_000_000) }, 0);

    // Zero-dimension errors on `TIFFDefaultStripSize`, `TIFFDefaultTileSize`, `TIFFComputeStrip`,
    // `TIFFNumberOfStrips`, `TIFFComputeTile`, `TIFFNumberOfTiles`.
    // SAFETY: Valid `gtif`.
    assert_eq!(unsafe { TIFFCreateDirectory(gtif) }, 0);
    set_tag(gtif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![0]));
    set_tag(gtif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4]));
    set_tag(gtif, TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![0]));
    set_tag(gtif, TIFFTAG_TILEWIDTH, TagValue::Long(vec![0]));
    set_tag(gtif, TIFFTAG_TILELENGTH, TagValue::Long(vec![0]));
    let (mut dtw, mut dth) = (16u32, 16u32);
    // SAFETY: Valid `gtif` with intentionally zeroed extents.
    unsafe {
        assert_eq!(TIFFDefaultStripSize(gtif, 0), 0);
        TIFFDefaultTileSize(gtif, &raw mut dtw, &raw mut dth);
        assert_eq!(TIFFComputeStrip(gtif, 0, 0), 0);
        assert_eq!(TIFFNumberOfStrips(gtif), 0);
        assert_eq!(TIFFComputeTile(gtif, 0, 0, 0, 0), 0);
        assert_eq!(TIFFNumberOfTiles(gtif), 0);
        TIFFClose(gtif);
    }

    // 5. Strile zero bytecount, sparse `offset == 0`, truncated strile, zero-fill on read error,
    // read-only write rejections, and tiled `TIFFReadFromUserBuffer`.
    let e_state = Mutex::new(MemClientState {
        data: Vec::new(),
        pos: 0,
        close_calls: 0,
    });
    let etif = open_mem_client(&e_state, c"w");
    assert!(!etif.is_null());
    // Directory 0: strip with `RowsPerStrip` unset (`u32::MAX`) + zeroed striles via `TIFFSetupStrips`.
    set_tag(etif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4]));
    set_tag(etif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2]));
    set_tag(etif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
    set_tag(etif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]));
    // SAFETY: Valid `etif`.
    unsafe {
        assert_eq!(TIFFSetupStrips(etif), 1);
        assert_eq!(TIFFWriteDirectory(etif), 1);
    }
    // Directory 1: strip with `offset == 0` and non-zero `bytecount = 10` (`TIFFTAG_STRIPOFFSETS`).
    set_tag(etif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4]));
    set_tag(etif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2]));
    set_tag(etif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
    set_tag(etif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]));
    set_tag(etif, TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2]));
    set_tag(etif, TIFFTAG_STRIPOFFSETS, TagValue::Long8(vec![0]));
    set_tag(etif, TIFFTAG_STRIPBYTECOUNTS, TagValue::Long8(vec![10]));
    // SAFETY: Valid `etif`.
    assert_eq!(unsafe { TIFFWriteDirectory(etif) }, 1);
    // Directory 2: strip whose offset points past EOF -> partial read hits `UnexpectedEof`.
    set_tag(etif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4]));
    set_tag(etif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2]));
    set_tag(etif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
    set_tag(etif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]));
    set_tag(etif, TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2]));
    set_tag(etif, TIFFTAG_STRIPOFFSETS, TagValue::Long8(vec![999_999]));
    set_tag(etif, TIFFTAG_STRIPBYTECOUNTS, TagValue::Long8(vec![8]));
    // SAFETY: Valid `etif`.
    assert_eq!(unsafe { TIFFWriteDirectory(etif) }, 1);
    // Directory 3: tiled image with zero striles for `TIFFReadEncodedTile` error + `TIFFReadFromUserBuffer`.
    set_tag(etif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4]));
    set_tag(etif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4]));
    set_tag(etif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
    set_tag(etif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]));
    set_tag(etif, TIFFTAG_TILEWIDTH, TagValue::Long(vec![4]));
    set_tag(etif, TIFFTAG_TILELENGTH, TagValue::Long(vec![4]));
    // SAFETY: Valid `etif`.
    unsafe {
        assert_eq!(TIFFSetupStrips(etif), 1);
        assert_eq!(TIFFWriteDirectory(etif), 1);
        TIFFClose(etif);
    }

    e_state.lock().expect("lock").pos = 0;
    let rtif = open_mem_client(&e_state, c"r");
    assert!(!rtif.is_null());
    let mut zbuf = [0xAAu8; 16];
    // SAFETY: Dir 0 tests `bytecount == 0`, out-of-range strip, `ReadEncodedStrip` zero-fill,
    // and read-only write rejection.
    unsafe {
        assert_eq!(TIFFRawStripSize64(rtif, 0), u64::MAX);
        assert_eq!(TIFFReadRawStrip(rtif, 0, zbuf.as_mut_ptr().cast(), -1), -1);
        assert_eq!(
            TIFFReadRawStrip(rtif, 99, zbuf.as_mut_ptr().cast(), -1),
            -1
        );
        assert_eq!(TIFFReadRawTile(rtif, 0, zbuf.as_mut_ptr().cast(), -1), -1);
        assert_eq!(
            TIFFReadEncodedStrip(rtif, 99, zbuf.as_mut_ptr().cast(), -1),
            -1
        );
        assert_eq!(
            TIFFReadEncodedStrip(rtif, 0, zbuf.as_mut_ptr().cast(), -1),
            -1
        );
        assert_eq!(&zbuf[..8], &[0u8; 8]);
        assert_eq!(
            TIFFWriteEncodedStrip(rtif, 0, zbuf.as_ptr().cast_mut().cast(), 8),
            -1
        );
        assert_eq!(
            TIFFWriteRawStrip(rtif, 0, zbuf.as_ptr().cast_mut().cast(), 8),
            -1
        );
        assert_eq!(
            TIFFWriteRawTile(rtif, 0, zbuf.as_ptr().cast_mut().cast(), 16),
            -1
        );
    }
    // Dir 1: sparse `offset == 0` with partial size -> returns `0`.
    // SAFETY: Valid `rtif`.
    assert_eq!(unsafe { TIFFReadDirectory(rtif) }, 1);
    assert_eq!(
        // SAFETY: Valid `rtif`.
        unsafe { TIFFReadRawStrip(rtif, 0, zbuf.as_mut_ptr().cast(), 4) },
        0
    );
    // Dir 2: offset past EOF -> partial `TIFFReadRawStrip(..., 4)` fails cleanly.
    // SAFETY: Valid `rtif`.
    assert_eq!(unsafe { TIFFReadDirectory(rtif) }, 1);
    assert_eq!(
        // SAFETY: Valid `rtif`.
        unsafe { TIFFReadRawStrip(rtif, 0, zbuf.as_mut_ptr().cast(), 4) },
        -1
    );
    // Dir 3: empty tile fails `TIFFReadEncodedTile` (zeroing `zbuf`), while tiled
    // `TIFFReadFromUserBuffer` succeeds on 16 raw bytes and fails cleanly on empty input.
    // SAFETY: Valid `rtif`.
    assert_eq!(unsafe { TIFFReadDirectory(rtif) }, 1);
    zbuf.fill(0xBB);
    let mut tile_in = [0x42u8; 16];
    // SAFETY: Valid `rtif`, `zbuf`, `tile_in`.
    unsafe {
        assert_eq!(
            TIFFReadEncodedTile(rtif, 0, zbuf.as_mut_ptr().cast(), -1),
            -1
        );
        assert_eq!(zbuf, [0u8; 16]);
        assert_eq!(
            TIFFReadFromUserBuffer(
                rtif,
                0,
                tile_in.as_mut_ptr().cast(),
                16,
                zbuf.as_mut_ptr().cast(),
                16,
            ),
            1
        );
        assert_eq!(zbuf, [0x42u8; 16]);
        // `P0 #3`: overlapping `inbuf` and `outbuf` copy via temp buffer without aliasing UB.
        let mut shared = [0x42u8; 24];
        assert_eq!(
            TIFFReadFromUserBuffer(
                rtif,
                0,
                shared.as_mut_ptr().cast(),
                16,
                shared.as_mut_ptr().add(4).cast(),
                16,
            ),
            1
        );
        assert_eq!(&shared[4..20], &[0x42u8; 16]);
        assert_eq!(
            TIFFReadFromUserBuffer(
                rtif,
                0,
                shared.as_mut_ptr().cast(),
                16,
                shared.as_mut_ptr().cast(),
                16,
            ),
            1
        );
        assert_eq!(&shared[..16], &[0x42u8; 16]);
        assert_eq!(
            TIFFReadFromUserBuffer(
                rtif,
                0,
                tile_in.as_mut_ptr().cast(),
                2,
                zbuf.as_mut_ptr().cast(),
                16,
            ),
            0
        );
        TIFFClose(rtif);
    }

    // Incomplete/empty IFD handle tests geometry & I/O error branches + integer overflow clamp.
    let empty_state = Mutex::new(MemClientState {
        data: Vec::new(),
        pos: 0,
        close_calls: 0,
    });
    let etif2 = open_mem_client(&empty_state, c"w");
    assert!(!etif2.is_null());
    let mut dummy = [0u8; 32];
    // SAFETY: Testing error paths on empty directory (`ImageWidth` unset) and `u64::MAX` overflow.
    unsafe {
        assert_eq!(
            crate::handle::ffi_guard_result(etif2, "overflow_test", 0, |_| {
                tiff_core::math::cast_u64_to_ssize(u64::MAX, "overflow_test")
            }),
            0
        );
        assert_eq!(TIFFScanlineSize64(etif2), 0);
        assert_eq!(TIFFRasterScanlineSize64(etif2), 0);
        assert_eq!(TIFFStripSize64(etif2), 0);
        assert_eq!(TIFFVStripSize64(etif2, 2), 0);
        assert_eq!(TIFFTileRowSize64(etif2), 0);
        assert_eq!(TIFFTileSize64(etif2), 0);
        assert_eq!(TIFFVTileSize64(etif2, 2), 0);
        assert_eq!(TIFFComputeStrip(etif2, 0, 0), 0);
        assert_eq!(TIFFNumberOfStrips(etif2), 1);
        assert_eq!(TIFFComputeTile(etif2, 0, 0, 0, 0), 0);
        assert_eq!(TIFFNumberOfTiles(etif2), 0);
        set_tag(etif2, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![u32::MAX]));
        set_tag(etif2, TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![1]));
        set_tag(
            etif2,
            TIFFTAG_PLANARCONFIG,
            TagValue::Short(vec![PLANARCONFIG_SEPARATE]),
        );
        set_tag(etif2, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![2]));
        assert_eq!(TIFFNumberOfStrips(etif2), 0);
        assert_eq!(TIFFComputeStrip(etif2, 0, 0), 0);
        set_tag(etif2, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]));
        set_tag(etif2, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![0]));
        assert_eq!(TIFFReadScanline(etif2, dummy.as_mut_ptr().cast(), 0, 0), -1);
        assert_eq!(TIFFWriteScanline(etif2, dummy.as_mut_ptr().cast(), 0, 0), -1);
        assert_eq!(
            TIFFReadEncodedStrip(etif2, 0, dummy.as_mut_ptr().cast(), -1),
            -1
        );
        assert_eq!(
            TIFFReadRawStrip(etif2, 0, dummy.as_mut_ptr().cast(), -1),
            -1
        );
        assert_eq!(
            TIFFReadEncodedTile(etif2, 0, dummy.as_mut_ptr().cast(), -1),
            -1
        );
        assert_eq!(TIFFWriteEncodedTile(etif2, 0, dummy.as_mut_ptr().cast(), 8), -1);
        assert_eq!(TIFFReadTile(etif2, dummy.as_mut_ptr().cast(), 0, 0, 0, 0), -1);
        assert_eq!(TIFFWriteTile(etif2, dummy.as_mut_ptr().cast(), 0, 0, 0, 0), -1);
        // Set tiled dimensions with `BitsPerSample = 0` so `is_tiled()` is true while
        // `tile_size64()` fails inside `TIFFReadEncodedTile` / `TIFFWriteEncodedTile` / tile I/O.
        set_tag(etif2, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16]));
        set_tag(etif2, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16]));
        set_tag(etif2, TIFFTAG_TILEWIDTH, TagValue::Long(vec![16]));
        set_tag(etif2, TIFFTAG_TILELENGTH, TagValue::Long(vec![16]));
        set_tag(etif2, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![0]));
        assert_eq!(
            TIFFReadEncodedTile(etif2, 0, dummy.as_mut_ptr().cast(), -1),
            -1
        );
        assert_eq!(
            TIFFWriteEncodedTile(etif2, 0, dummy.as_mut_ptr().cast(), 8),
            -1
        );
        assert_eq!(TIFFReadTile(etif2, dummy.as_mut_ptr().cast(), 0, 0, 0, 0), -1);
        assert_eq!(TIFFWriteTile(etif2, dummy.as_mut_ptr().cast(), 0, 0, 0, 0), -1);
        assert_eq!(TIFFVTileSize64(etif2, 2), 0);
        // Overflow tile count to cover `number_of_tiles()` error inside `TIFFReadEncodedTile`.
        set_tag(etif2, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![u32::MAX]));
        set_tag(etif2, TIFFTAG_TILELENGTH, TagValue::Long(vec![1]));
        set_tag(
            etif2,
            TIFFTAG_PLANARCONFIG,
            TagValue::Short(vec![PLANARCONFIG_SEPARATE]),
        );
        set_tag(etif2, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![2]));
        assert_eq!(
            TIFFReadEncodedTile(etif2, 0, dummy.as_mut_ptr().cast(), -1),
            -1
        );
        assert_eq!(
            TIFFReadRawTile(etif2, 0, dummy.as_mut_ptr().cast(), -1),
            -1
        );
        assert_eq!(
            TIFFWriteEncodedTile(etif2, 0, dummy.as_mut_ptr().cast(), 0),
            -1
        );
        assert_eq!(TIFFVStripSize(etif2, 0), 0);
        assert_eq!(TIFFVTileSize(etif2, 0), 0);
        TIFFClose(etif2);
    }

    // Partial `TIFFReadRawStrip` I/O read failure covers `doc.read_raw_at(offset, out)?` error,
    // plus partial-ok, user-buffer overflow/empty slices, re-entrant, and closed-pipe branches.
    let fail_state = Mutex::new(MemClientState {
        data: Vec::new(),
        pos: 0,
        close_calls: 0,
    });
    let fwtif = open_mem_client(&fail_state, c"w");
    set_tag(fwtif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8]));
    set_tag(fwtif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![1]));
    set_tag(fwtif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
    set_tag(fwtif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]));
    set_tag(fwtif, TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![1]));
    // SAFETY: Write 8 raw bytes and close.
    unsafe {
        assert_eq!(TIFFWriteRawStrip(fwtif, 0, dummy.as_mut_ptr().cast(), 8), 8);
        assert_eq!(TIFFWriteDirectory(fwtif), 1);
        TIFFClose(fwtif);
    }

    unsafe extern "C-unwind" fn fail_on_payload_read(
        cd: ThandleT,
        buf: *mut c_void,
        size: TmsizeT,
    ) -> TmsizeT {
        // SAFETY: Valid `cd` mutex.
        let st = unsafe { &*(cd as *const Mutex<MemClientState>) };
        let cur_pos = st.lock().expect("lock").pos;
        if cur_pos >= 8 && size == 4 {
            return -1;
        }
        // SAFETY: Delegate normal header/IFD reads.
        unsafe { mem_read(cd, buf, size) }
    }
    fail_state.lock().expect("lock").pos = 0;
    let f_ptr = (&raw const fail_state) as *mut Mutex<MemClientState> as ThandleT;
    // SAFETY: Valid callbacks.
    let frtif = unsafe {
        TIFFClientOpen(
            c"fail_read.tif".as_ptr(),
            c"r".as_ptr(),
            f_ptr,
            Some(fail_on_payload_read),
            Some(mem_write),
            Some(mem_seek),
            Some(mem_close),
            Some(mem_size),
            None,
            None,
        )
    };
    assert!(!frtif.is_null());
    // SAFETY: Cover partial failure/success, user-buffer overflow/empty, re-entrant, and closed-pipe paths.
    unsafe {
        assert_eq!(TIFFReadRawStrip(frtif, 0, dummy.as_mut_ptr().cast(), 4), -1);
        assert_eq!(TIFFReadRawStrip(frtif, 0, dummy.as_mut_ptr().cast(), 2), 2);
        assert_eq!(
            TIFFReadFromUserBuffer(
                frtif,
                0,
                (usize::MAX - 4) as *mut c_void,
                16,
                dummy.as_mut_ptr().cast(),
                16,
            ),
            0
        );
        assert_eq!(
            TIFFReadFromUserBuffer(
                frtif,
                0,
                dummy.as_mut_ptr().cast(),
                0,
                dummy.as_mut_ptr().cast(),
                0,
            ),
            0
        );
        assert_eq!(TIFFIsByteSwapped(frtif), 0);
        {
            let _held = (*frtif).pipe.borrow_mut();
            assert_eq!(TIFFIsTiled(frtif), 0);
            assert_eq!(TIFFRawStripSize64(frtif, 0), u64::MAX);
            assert_eq!(TIFFReadBufferSetup(frtif, dummy.as_mut_ptr().cast(), 16), 0);
            assert_eq!(TIFFWriteBufferSetup(frtif, dummy.as_mut_ptr().cast(), 16), 0);
            let (mut tw, mut th) = (16_u32, 16_u32);
            TIFFDefaultTileSize(frtif, &mut tw, &mut th);
            assert_eq!(TIFFGetMaxCompressionRatio(frtif), 0);
            assert_eq!(TIFFFlush(frtif), 1);
            assert_eq!(TIFFFlushData(frtif), 0);
            assert_eq!(TIFFScanlineSize64(frtif), 0);
            assert_eq!(TIFFScanlineSize(frtif), 0);
            assert_eq!(TIFFCheckTile(frtif, 0, 0, 0, 0), 0);
            assert_eq!(TIFFNumberOfStrips(frtif), 0);
            assert_eq!(TIFFWriteScanline(frtif, dummy.as_mut_ptr().cast(), 0, 0), -1);
            assert_eq!(
                TIFFReadEncodedStrip(frtif, 0, dummy.as_mut_ptr().cast(), 8),
                -1
            );
            assert_eq!(
                TIFFWriteEncodedStrip(frtif, 0, dummy.as_mut_ptr().cast(), 8),
                -1
            );
            assert_eq!(
                TIFFReadEncodedTile(frtif, 0, dummy.as_mut_ptr().cast(), 8),
                -1
            );
            assert_eq!(
                TIFFWriteEncodedTile(frtif, 0, dummy.as_mut_ptr().cast(), 8),
                -1
            );
            assert_eq!(TIFFReadTile(frtif, dummy.as_mut_ptr().cast(), 0, 0, 0, 0), -1);
            assert_eq!(TIFFWriteTile(frtif, dummy.as_mut_ptr().cast(), 0, 0, 0, 0), -1);
            assert_eq!(
                TIFFReadFromUserBuffer(
                    frtif,
                    0,
                    dummy.as_mut_ptr().cast(),
                    8,
                    dummy.as_mut_ptr().cast(),
                    8,
                ),
                0
            );
            assert_eq!(TIFFReadRawStrip(frtif, 0, dummy.as_mut_ptr().cast(), 8), -1);
        }
        let _closed_pipe = (*frtif).pipe.borrow_mut().take();
        assert_eq!(TIFFIsTiled(frtif), 0);
        assert_eq!(TIFFScanlineSize(frtif), 0);
        assert_eq!(
            TIFFReadFromUserBuffer(
                frtif,
                0,
                dummy.as_mut_ptr().cast(),
                8,
                dummy.as_mut_ptr().cast(),
                8,
            ),
            0
        );
        TIFFCleanup(frtif);

        // Exercise `TIFFClientOpenExt` with non-null `TIFFOpenOptions*` and flush-on-close error.
        let ext_opts = TIFFOpenOptionsAlloc();
        assert!(!ext_opts.is_null());
        unsafe extern "C-unwind" fn fail_flush_write(
            _cd: ThandleT,
            _buf: *mut c_void,
            _size: TmsizeT,
        ) -> TmsizeT {
            -1
        }
        let fw_state = Mutex::new(MemClientState {
            data: Vec::new(),
            pos: 0,
            close_calls: 0,
        });
        let fw_ptr = (&raw const fw_state) as *mut Mutex<MemClientState> as ThandleT;
        let fwtif_ext = TIFFClientOpenExt(
            c"flush_err.tif".as_ptr(),
            c"w".as_ptr(),
            fw_ptr,
            Some(mem_read),
            Some(fail_flush_write),
            Some(mem_seek),
            Some(mem_close),
            Some(mem_size),
            None,
            None,
            ext_opts,
        );
        TIFFOpenOptionsFree(ext_opts);
        if !fwtif_ext.is_null() {
            {
                let _held_w = (*fwtif_ext).pipe.borrow_mut();
                assert_eq!(TIFFFlush(fwtif_ext), 0);
            }
            TIFFClose(fwtif_ext);
        }
    }
}

#[test]
fn test_wave7b_io_ffi_coverage() {
    let _diag_guard = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);

    // 1. strip_rows_and_start edge cases (u32::MAX, 0, invalid width=0).
    let mut geom = ImageGeometry {
        width: 8,
        length: 4,
        rows_per_strip: u32::MAX,
        ..ImageGeometry::default()
    };
    assert_eq!(strip_rows_and_start(&geom, 0).unwrap(), (4, 0));
    geom.rows_per_strip = 0;
    assert!(strip_rows_and_start(&geom, 0).is_err());
    geom.width = 0;
    assert!(strip_rows_and_start(&geom, 0).is_err());

    // 2. TIFFWriteRawStrip with cc=0 + query_doc_flag under borrowed / None pipe.
    let tmp = TempFileGuard::new("wave7b_cov");
    let c_path = tmp.c_path();
    let mode = CString::new("w").unwrap();
    // SAFETY: Valid C paths and mode pointers; handle closed below.
    unsafe {
        let tif = TIFFOpen(c_path.as_ptr(), mode.as_ptr());
        assert!(!tif.is_null());

        set_tag(tif, TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8]));
        set_tag(tif, TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4]));
        set_tag(tif, TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]));
        set_tag(tif, TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]));

        let mut dummy = [0_u8; 1];
        assert_eq!(TIFFWriteRawStrip(tif, 0, dummy.as_mut_ptr().cast(), 0), 0);

        {
            let _held = (*tif).pipe.borrow_mut();
            assert_eq!(TIFFIsTiled(tif), 0);
        }
        let saved = (*tif).pipe.borrow_mut().take();
        assert_eq!(TIFFIsTiled(tif), 0);
        *(*tif).pipe.borrow_mut() = saved;

        TIFFClose(tif);
    }
}

#[test]
fn test_stage7_capi_flush_multi_ifd_been_writing_and_subifds() {
    use crate::dir_ffi::{
        TIFFCheckpointDirectory, TIFFDeferStrileArrayWriting, TIFFNumberOfDirectories,
        TIFFSetDirectory, TIFFSetSubDirectory,
    };
    use tiff_core::tags::TIFFTAG_SUBIFD;

    #[allow(improper_ctypes)]
    unsafe extern "C-unwind" {
        fn TIFFSetField(tif: *mut TiffHandle, tag: u32, ...) -> c_int;
        fn TIFFGetField(tif: *mut TiffHandle, tag: u32, ...) -> c_int;
    }

    let _diag_guard = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);

    // 1. Multi-IFD TIFFFlush in "w" + `been_writing` clean vs dirty/forced behavior.
    let state = Mutex::new(MemClientState {
        data: Vec::new(),
        pos: 0,
        close_calls: 0,
    });
    let wtif = open_mem_client(&state, c"w");
    assert!(!wtif.is_null());
    // SAFETY: Valid writable handle with properly typed variadic args.
    unsafe {
        // Page 0: 4x2 minisblack; TIFFWriteScanline sets been_writing; TIFFFlush writes IFD #0,
        // resets to blank dir (offset == 0), and clears been_writing.
        assert_eq!(TIFFSetField(wtif, TIFFTAG_IMAGEWIDTH, 4_u32), 1);
        assert_eq!(TIFFSetField(wtif, TIFFTAG_IMAGELENGTH, 2_u32), 1);
        assert_eq!(TIFFSetField(wtif, TIFFTAG_BITSPERSAMPLE, 8_i32), 1);
        assert_eq!(TIFFSetField(wtif, TIFFTAG_SAMPLESPERPIXEL, 1_i32), 1);
        assert_eq!(TIFFSetField(wtif, TIFFTAG_PHOTOMETRIC, i32::from(PHOTOMETRIC_MINISBLACK)), 1);
        assert_eq!(TIFFSetField(wtif, TIFFTAG_ROWSPERSTRIP, 2_u32), 1);
        let mut r0 = [10_u8, 11, 12, 13];
        let mut r1 = [14_u8, 15, 16, 17];
        assert_eq!(TIFFWriteScanline(wtif, r0.as_mut_ptr().cast(), 0, 0), 1);
        assert_eq!(TIFFWriteScanline(wtif, r1.as_mut_ptr().cast(), 1, 0), 1);
        assert!((*wtif).been_writing.get());
        assert_eq!(TIFFFlush(wtif), 1);
        assert!(!(*wtif).been_writing.get());
        assert_eq!((*wtif).current_dir_offset.get(), 0);

        // Clean blank dir: TIFFFlush returns 1 without clearing been_writing.
        (*wtif).been_writing.set(true);
        assert_eq!(TIFFFlush(wtif), 1);
        assert!((*wtif).been_writing.get());
        (*wtif).been_writing.set(false);

        // Page 1: deferred striles + TIFFCheckpointDirectory -> write strip -> TIFFFlush forces
        // striles in place (keeps current_dir_offset != 0) and clears been_writing.
        assert_eq!(TIFFDeferStrileArrayWriting(wtif), 1);
        assert_eq!(TIFFSetField(wtif, TIFFTAG_IMAGEWIDTH, 8_u32), 1);
        assert_eq!(TIFFSetField(wtif, TIFFTAG_IMAGELENGTH, 1_u32), 1);
        assert_eq!(TIFFSetField(wtif, TIFFTAG_BITSPERSAMPLE, 8_i32), 1);
        assert_eq!(TIFFSetField(wtif, TIFFTAG_SAMPLESPERPIXEL, 1_i32), 1);
        assert_eq!(TIFFSetField(wtif, TIFFTAG_PHOTOMETRIC, i32::from(PHOTOMETRIC_MINISBLACK)), 1);
        assert_eq!(TIFFSetField(wtif, TIFFTAG_ROWSPERSTRIP, 1_u32), 1);
        assert_eq!(TIFFCheckpointDirectory(wtif), 1);
        let p1_off = (*wtif).current_dir_offset.get();
        assert_ne!(p1_off, 0);

        let mut p1_buf = [0x5A_u8; 8];
        assert_eq!(TIFFWriteEncodedStrip(wtif, 0, p1_buf.as_mut_ptr().cast(), 8), 8);
        assert!((*wtif).been_writing.get());
        assert_eq!(TIFFFlush(wtif), 1);
        assert!(!(*wtif).been_writing.get());
        assert_eq!((*wtif).current_dir_offset.get(), p1_off);

        // Clean checkpointed dir: TIFFFlush leaves been_writing untouched.
        (*wtif).been_writing.set(true);
        assert_eq!(TIFFFlush(wtif), 1);
        assert!((*wtif).been_writing.get());

        TIFFClose(wtif);
    }

    state.lock().expect("mem lock").pos = 0;
    let rtif = open_mem_client(&state, c"r");
    assert!(!rtif.is_null());
    // SAFETY: Valid read-only handle.
    unsafe {
        assert_eq!(TIFFNumberOfDirectories(rtif), 2);
        let mut w = 0_u32;
        assert_eq!(TIFFGetField(rtif, TIFFTAG_IMAGEWIDTH, &mut w), 1);
        assert_eq!(w, 4);
        let mut strip0 = [0_u8; 8];
        assert_eq!(TIFFReadEncodedStrip(rtif, 0, strip0.as_mut_ptr().cast(), -1), 8);
        assert_eq!(strip0, [10, 11, 12, 13, 14, 15, 16, 17]);

        assert_eq!(TIFFSetDirectory(rtif, 1), 1);
        assert_eq!(TIFFGetField(rtif, TIFFTAG_IMAGEWIDTH, &mut w), 1);
        assert_eq!(w, 8);
        let mut strip1 = [0_u8; 8];
        assert_eq!(TIFFReadEncodedStrip(rtif, 0, strip1.as_mut_ptr().cast(), -1), 8);
        assert_eq!(strip1, [0x5A; 8]);
        TIFFClose(rtif);
    }

    // 2. SubIFD child finalized via TIFFFlush and via TIFFClose patches parent SubIFD[0] cleanly.
    for (finalize_with_flush, fill) in [(true, 0x42_u8), (false, 0x7E_u8)] {
        let sub_state = Mutex::new(MemClientState {
            data: Vec::new(),
            pos: 0,
            close_calls: 0,
        });
        let st = open_mem_client(&sub_state, c"w");
        assert!(!st.is_null());
        // SAFETY: Valid writable handle for SubIFD test.
        unsafe {
            assert_eq!(TIFFSetField(st, TIFFTAG_IMAGEWIDTH, 4_u32), 1);
            assert_eq!(TIFFSetField(st, TIFFTAG_IMAGELENGTH, 2_u32), 1);
            assert_eq!(TIFFSetField(st, TIFFTAG_BITSPERSAMPLE, 8_i32), 1);
            assert_eq!(TIFFSetField(st, TIFFTAG_SAMPLESPERPIXEL, 1_i32), 1);
            assert_eq!(TIFFSetField(st, TIFFTAG_PHOTOMETRIC, i32::from(PHOTOMETRIC_MINISBLACK)), 1);
            let sub_arr = [0_u64; 1];
            assert_eq!(TIFFSetField(st, TIFFTAG_SUBIFD, 1_i32, sub_arr.as_ptr()), 1);
            let mut parent_pix = [0x11_u8; 8];
            assert_eq!(TIFFWriteEncodedStrip(st, 0, parent_pix.as_mut_ptr().cast(), 8), 8);
            assert_eq!(TIFFWriteDirectory(st), 1);

            assert_eq!(TIFFSetField(st, TIFFTAG_IMAGEWIDTH, 2_u32), 1);
            assert_eq!(TIFFSetField(st, TIFFTAG_IMAGELENGTH, 2_u32), 1);
            assert_eq!(TIFFSetField(st, TIFFTAG_BITSPERSAMPLE, 8_i32), 1);
            assert_eq!(TIFFSetField(st, TIFFTAG_SAMPLESPERPIXEL, 1_i32), 1);
            assert_eq!(TIFFSetField(st, TIFFTAG_PHOTOMETRIC, i32::from(PHOTOMETRIC_MINISBLACK)), 1);
            let mut child_pix = [fill; 4];
            assert_eq!(TIFFWriteEncodedStrip(st, 0, child_pix.as_mut_ptr().cast(), 4), 4);
            if finalize_with_flush {
                assert_eq!(TIFFFlush(st), 1);
            }
            TIFFClose(st);
        }

        sub_state.lock().expect("mem lock").pos = 0;
        let sr = open_mem_client(&sub_state, c"r");
        assert!(!sr.is_null());
        // SAFETY: Valid read-only handle inspecting SubIFD hierarchy.
        unsafe {
            assert_eq!(TIFFNumberOfDirectories(sr), 1);
            let mut sub_cnt = 0_u16;
            let mut sub_ptr: *const u64 = std::ptr::null();
            assert_eq!(TIFFGetField(sr, TIFFTAG_SUBIFD, &mut sub_cnt, &mut sub_ptr), 1);
            assert_eq!(sub_cnt, 1);
            assert!(*sub_ptr > 0);
            assert_eq!(TIFFSetSubDirectory(sr, *sub_ptr), 1);
            let mut cw = 0_u32;
            assert_eq!(TIFFGetField(sr, TIFFTAG_IMAGEWIDTH, &mut cw), 1);
            assert_eq!(cw, 2);
            let mut out_child = [0_u8; 4];
            assert_eq!(TIFFReadEncodedStrip(sr, 0, out_child.as_mut_ptr().cast(), -1), 4);
            assert_eq!(out_child, [fill; 4]);
            TIFFClose(sr);
        }
    }
}

