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

//! Stream open/close/cleanup/flush, handle state accessors, geometry sizing, and scanline/strip/tile
//! pixel & raw I/O C ABI (`tif_open.c`, `tif_unix.c`, `tif_close.c`, `tif_flush.c`,
//! `tif_strip.c`, `tif_tile.c`, `tif_read.c`, `tif_write.c`).

use std::ffi::{c_char, c_int, c_void, CStr, OsStr};
use std::fs::{File, OpenOptions as FsOpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::mem::ManuallyDrop;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::{FromRawFd, IntoRawFd};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use tiff_codecs::pipeline::TiffPipeline;
use tiff_codecs::registry::CodecRegistry;
use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::math::{cast_u64_to_ssize, multiply_64};
use tiff_core::tags::COMPRESSION_NONE;
use tiff_io::directory::TiffDocument;
use tiff_io::geometry::ImageGeometry;
use tiff_io::stream::{ClientCallbackIo, ClientIoOps, OpenAccess, OpenMode, SeekOrigin};

use crate::handle::{
    make_c_doc_tag_extender, CClientIoOps, CapiDiagnosticHandler, CTiffOpenOptions, ClientProcs,
    HandleOpenOpts, TIFFCloseProc, TIFFMapFileProc, TIFFReadWriteProc, TIFFSeekProc, TIFFSizeProc,
    TIFFUnmapFileProc, ThandleT, TiffHandle, TmsizeT, ToffT, ffi_guard_const_ptr, ffi_guard_int,
    ffi_guard_ptr, ffi_guard_val, ffi_guard_void,
};

#[cfg(test)]
#[path = "io_ffi_tests.rs"]
mod io_ffi_tests;

extern "C" {
    fn close(fd: c_int) -> c_int;
}

/// Wraps `ClientIoOps` so failures during `TiffDocument::open_client` never invoke `close()`.
struct GuardedClientOps<T: ClientIoOps> {
    inner: T,
    close_armed: Arc<AtomicBool>,
}

impl<T: ClientIoOps> ClientIoOps for GuardedClientOps<T> {
    fn read(&mut self, buf: &mut [u8]) -> TiffResult<usize> {
        self.inner.read(buf)
    }

    fn write(&mut self, buf: &[u8]) -> TiffResult<usize> {
        self.inner.write(buf)
    }

    fn seek(&mut self, offset: u64, origin: SeekOrigin) -> TiffResult<u64> {
        self.inner.seek(offset, origin)
    }

    fn close(&mut self) -> TiffResult<()> {
        if self.close_armed.load(Ordering::Acquire) {
            self.inner.close()
        } else {
            Ok(())
        }
    }

    fn size(&mut self) -> TiffResult<u64> {
        self.inner.size()
    }
}

#[inline]
unsafe fn handle_ref<'a>(tif: *mut TiffHandle) -> Option<&'a TiffHandle> {
    if tif.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees non-null `tif` points to a valid live `TiffHandle`.
    Some(unsafe { &*tif })
}

fn emit_early_diag(opts: HandleOpenOpts, clientdata: usize, diag: &Diagnostic) {
    let handler = CapiDiagnosticHandler::new(
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(clientdata)),
        opts,
    );
    handler.dispatch_diag(diag);
}

unsafe extern "C" fn c_dummy_map_proc(
    _fd: ThandleT,
    _pbase: *mut *mut c_void,
    _psize: *mut ToffT,
) -> c_int {
    0
}

unsafe extern "C" fn c_dummy_unmap_proc(_fd: ThandleT, _base: *mut c_void, _size: ToffT) {}

unsafe extern "C" fn c_posix_read_proc(
    fd_handle: ThandleT,
    buf: *mut c_void,
    size: TmsizeT,
) -> TmsizeT {
    let fd = fd_handle as isize as c_int;
    if fd < 0 || buf.is_null() || size < 0 {
        return -1;
    }
    if size == 0 {
        return 0;
    }
    // SAFETY: `fd >= 0` and wrapped in `ManuallyDrop` so we do not take ownership or close it;
    // caller guarantees `buf` is writable for `size` bytes.
    let file = unsafe { ManuallyDrop::new(File::from_raw_fd(fd)) };
    // SAFETY: `size > 0` checked above and fits `usize` on 64-bit targets.
    let slice = unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), size as usize) };
    match (&*file).read(slice) {
        Ok(n) => TmsizeT::try_from(n).unwrap_or(-1),
        Err(_) => -1,
    }
}

unsafe extern "C" fn c_posix_write_proc(
    fd_handle: ThandleT,
    buf: *mut c_void,
    size: TmsizeT,
) -> TmsizeT {
    let fd = fd_handle as isize as c_int;
    if fd < 0 || buf.is_null() || size < 0 {
        return -1;
    }
    if size == 0 {
        return 0;
    }
    // SAFETY: `fd >= 0` and wrapped in `ManuallyDrop` so we do not take ownership or close it;
    // caller guarantees `buf` is readable for `size` bytes.
    let file = unsafe { ManuallyDrop::new(File::from_raw_fd(fd)) };
    // SAFETY: `size > 0` checked above and fits `usize` on 64-bit targets.
    let slice = unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), size as usize) };
    match (&*file).write(slice) {
        Ok(n) => TmsizeT::try_from(n).unwrap_or(-1),
        Err(_) => -1,
    }
}

unsafe extern "C" fn c_posix_seek_proc(
    fd_handle: ThandleT,
    offset: ToffT,
    whence: c_int,
) -> ToffT {
    let fd = fd_handle as isize as c_int;
    if fd < 0 {
        return u64::MAX;
    }
    let seek_from = match whence {
        0 => SeekFrom::Start(offset),
        1 => SeekFrom::Current(offset as i64),
        2 => SeekFrom::End(offset as i64),
        _ => return u64::MAX,
    };
    // SAFETY: `fd >= 0` and wrapped in `ManuallyDrop` so `File` does not close it.
    let mut file = unsafe { ManuallyDrop::new(File::from_raw_fd(fd)) };
    file.seek(seek_from).unwrap_or(u64::MAX)
}

unsafe extern "C" fn c_posix_close_proc(fd_handle: ThandleT) -> c_int {
    let fd = fd_handle as isize as c_int;
    if fd < 0 {
        return -1;
    }
    // SAFETY: Caller invoked close on the raw file descriptor owned by this handle.
    unsafe { close(fd) }
}

unsafe extern "C" fn c_posix_size_proc(fd_handle: ThandleT) -> ToffT {
    let fd = fd_handle as isize as c_int;
    if fd < 0 {
        return u64::MAX;
    }
    // SAFETY: `fd >= 0` and wrapped in `ManuallyDrop` so `File` does not close it.
    let file = unsafe { ManuallyDrop::new(File::from_raw_fd(fd)) };
    file.metadata().map_or(u64::MAX, |m| m.len())
}

#[allow(clippy::too_many_arguments)]
unsafe fn open_client_internal(
    name: *const c_char,
    mode: *const c_char,
    clientdata: ThandleT,
    fileno: c_int,
    readproc: TIFFReadWriteProc,
    writeproc: TIFFReadWriteProc,
    seekproc: TIFFSeekProc,
    closeproc: TIFFCloseProc,
    sizeproc: TIFFSizeProc,
    mapproc: TIFFMapFileProc,
    unmapproc: TIFFUnmapFileProc,
    opts: *mut CTiffOpenOptions,
) -> *mut TiffHandle {
    // SAFETY: Null pointer check precedes C dereference.
    let c_opts = if opts.is_null() { None } else { Some(unsafe { &*opts }) };
    let (handle_opts, rust_opts) = HandleOpenOpts::from_c_opts(c_opts);
    let clientdata_usize = clientdata as usize;

    if mode.is_null() {
        emit_early_diag(
            handle_opts,
            clientdata_usize,
            &Diagnostic::error("TIFFOpen", "\"%s\": Bad mode", vec![DiagArg::Str("(null)".into())]),
        );
        return null_mut();
    }
    // SAFETY: Caller guarantees non-null `mode` is NUL-terminated.
    let mode_str = unsafe { CStr::from_ptr(mode) }.to_string_lossy().into_owned();
    let parsed_mode = match OpenMode::parse(&mode_str) {
        Ok(m) => m,
        Err(err) => {
            emit_early_diag(handle_opts, clientdata_usize, &err.to_diagnostic());
            return null_mut();
        }
    };

    if name.is_null() {
        emit_early_diag(
            handle_opts,
            clientdata_usize,
            &Diagnostic::error("TIFFClientOpenExt", "Invalid NULL filename", vec![]),
        );
        return null_mut();
    }
    // SAFETY: Caller guarantees non-null `name` is NUL-terminated.
    let name_str = unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned();

    let procs = ClientProcs {
        read_proc: readproc,
        write_proc: writeproc,
        seek_proc: seekproc,
        close_proc: closeproc,
        size_proc: sizeproc,
        map_proc: mapproc.or(Some(c_dummy_map_proc)),
        unmap_proc: unmapproc.or(Some(c_dummy_unmap_proc)),
    };

    let cd_atomic = Arc::new(AtomicUsize::new(clientdata_usize));
    let ptr_slot = Arc::new(AtomicUsize::new(0));
    let handle_box = Box::new(TiffHandle::new(
        &name_str,
        parsed_mode.access.posix_open_mode(),
        fileno,
        Arc::clone(&cd_atomic),
        Arc::clone(&ptr_slot),
        procs,
        handle_opts,
        None,
    ));
    let tif_ptr = Box::into_raw(handle_box);
    // SAFETY: `tif_ptr` was just heap-allocated via `Box::into_raw`.
    let handle = unsafe { &*tif_ptr };
    handle.bind_self_ptr(tif_ptr);

    if readproc.is_none()
        || writeproc.is_none()
        || seekproc.is_none()
        || closeproc.is_none()
        || sizeproc.is_none()
    {
        handle.emit_diag(&Diagnostic::error(
            "TIFFClientOpenExt",
            "One of the client procedures is NULL pointer.",
            vec![],
        ));
        // SAFETY: `tif_ptr` owns `TiffHandle` with `pipe = None`, so `closeproc` is not invoked.
        drop(unsafe { Box::from_raw(tif_ptr) });
        return null_mut();
    }

    let close_armed = Arc::new(AtomicBool::new(false));
    let guarded_ops = GuardedClientOps {
        inner: CClientIoOps::new(cd_atomic, procs),
        close_armed: Arc::clone(&close_armed),
    };
    let client_io = ClientCallbackIo::new(Box::new(guarded_ops), name_str);
    let diag = Arc::new(CapiDiagnosticHandler::new(
        Arc::clone(&handle.tif_ptr_slot),
        Arc::clone(&handle.clientdata),
        handle_opts,
    ));
    let extender = Some(make_c_doc_tag_extender(Arc::clone(&handle.tif_ptr_slot)));
    let registry = CodecRegistry::default_registry().clone();

    match TiffDocument::open_client(
        client_io,
        &mode_str,
        rust_opts,
        diag,
        Some(registry.as_factory()),
        clientdata_usize,
        extender,
    ) {
        Ok(doc) => {
            close_armed.store(true, Ordering::Release);
            let pipe = TiffPipeline::from_document(doc, registry);
            *handle.pipe.borrow_mut() = Some(pipe);
            tif_ptr
        }
        Err(err) => {
            handle.emit_error("TIFFClientOpenExt", &err);
            // SAFETY: `close_armed` remains false so dropping open failure never calls `closeproc`.
            drop(unsafe { Box::from_raw(tif_ptr) });
            null_mut()
        }
    }
}

/// C ABI `TIFFOpen`: opens a filesystem path using default open options.
///
/// # Safety
///
/// `name` and `mode` must be valid NUL-terminated C strings.
#[no_mangle]
pub unsafe extern "C" fn TIFFOpen(name: *const c_char, mode: *const c_char) -> *mut TiffHandle {
    // SAFETY: Null options are permitted by `TIFFOpenExt`.
    unsafe { TIFFOpenExt(name, mode, null_mut()) }
}

/// C ABI `TIFFOpenExt`: opens a filesystem path with optional `TIFFOpenOptions`.
///
/// # Safety
///
/// `name` and `mode` must be valid NUL-terminated C strings; `opts` if non-null must be valid.
#[no_mangle]
pub unsafe extern "C" fn TIFFOpenExt(
    name: *const c_char,
    mode: *const c_char,
    opts: *mut CTiffOpenOptions,
) -> *mut TiffHandle {
    ffi_guard_ptr(|| {
        // SAFETY: Null check precedes dereference.
        let c_opts = if opts.is_null() { None } else { Some(unsafe { &*opts }) };
        let (handle_opts, _) = HandleOpenOpts::from_c_opts(c_opts);

        if mode.is_null() {
            emit_early_diag(
                handle_opts,
                0,
                &Diagnostic::error("TIFFOpen", "\"%s\": Bad mode", vec![DiagArg::Str("(null)".into())]),
            );
            return null_mut();
        }
        // SAFETY: Caller guarantees non-null `mode` is NUL-terminated.
        let mode_str = unsafe { CStr::from_ptr(mode) }.to_string_lossy().into_owned();
        let parsed_mode = match OpenMode::parse(&mode_str) {
            Ok(m) => m,
            Err(err) => {
                emit_early_diag(handle_opts, 0, &err.to_diagnostic());
                return null_mut();
            }
        };

        if name.is_null() {
            emit_early_diag(
                handle_opts,
                0,
                &Diagnostic::error("TIFFOpen", "Invalid NULL filename", vec![]),
            );
            return null_mut();
        }
        // SAFETY: Caller guarantees non-null `name` is NUL-terminated.
        let name_cstr = unsafe { CStr::from_ptr(name) };
        let path = Path::new(OsStr::from_bytes(name_cstr.to_bytes()));

        let mut fs_opts = FsOpenOptions::new();
        fs_opts.read(true);
        match parsed_mode.access {
            OpenAccess::Read => {}
            OpenAccess::ReadWrite => {
                fs_opts.write(true);
            }
            OpenAccess::WriteTruncate => {
                fs_opts.write(true).create(true).truncate(true);
            }
            OpenAccess::Append => {
                fs_opts.write(true).create(true);
            }
        }

        let file = match fs_opts.open(path) {
            Ok(f) => f,
            Err(err) => {
                let diag = Diagnostic::error(
                    "TIFFOpen",
                    "%s: %s",
                    vec![
                        DiagArg::Str(name_cstr.to_string_lossy().into_owned()),
                        DiagArg::Str(err.to_string()),
                    ],
                );
                emit_early_diag(handle_opts, 0, &diag);
                return null_mut();
            }
        };

        let raw_fd = file.into_raw_fd();
        // SAFETY: `raw_fd` was just opened exclusively by us; if `TIFFFdOpenExt` fails,
        // `TIFFFdOpenExt` guarantees it leaves `raw_fd` open so we close it exactly once below.
        let tif = unsafe { TIFFFdOpenExt(raw_fd, name, mode, opts) };
        if tif.is_null() {
            // SAFETY: `raw_fd` was opened above and not closed on failure inside `TIFFFdOpenExt`.
            unsafe { close(raw_fd) };
        }
        tif
    })
}

/// C ABI `TIFFFdOpen`: wraps an open POSIX file descriptor `fd` without taking close ownership if
/// opening fails.
///
/// # Safety
///
/// `name` and `mode` must be valid NUL-terminated C strings.
#[no_mangle]
pub unsafe extern "C" fn TIFFFdOpen(
    fd: c_int,
    name: *const c_char,
    mode: *const c_char,
) -> *mut TiffHandle {
    // SAFETY: Null options are permitted by `TIFFFdOpenExt`.
    unsafe { TIFFFdOpenExt(fd, name, mode, null_mut()) }
}

/// C ABI `TIFFFdOpenExt`: wraps POSIX `fd` with optional `TIFFOpenOptions`.
///
/// # Safety
///
/// `name` and `mode` must be valid NUL-terminated C strings; `opts` if non-null must be valid.
#[no_mangle]
pub unsafe extern "C" fn TIFFFdOpenExt(
    fd: c_int,
    name: *const c_char,
    mode: *const c_char,
    opts: *mut CTiffOpenOptions,
) -> *mut TiffHandle {
    ffi_guard_ptr(|| {
        let fd_handle = (fd as isize) as ThandleT;
        // SAFETY: All POSIX fd procs handle `fd < 0` safely and `open_client_internal` does not
        // close `fd` if open fails.
        unsafe {
            open_client_internal(
                name,
                mode,
                fd_handle,
                fd,
                Some(c_posix_read_proc),
                Some(c_posix_write_proc),
                Some(c_posix_seek_proc),
                Some(c_posix_close_proc),
                Some(c_posix_size_proc),
                Some(c_dummy_map_proc),
                Some(c_dummy_unmap_proc),
                opts,
            )
        }
    })
}

/// C ABI `TIFFClientOpen`: opens a callback-backed TIFF stream with default options.
///
/// # Safety
///
/// `name` and `mode` must be valid NUL-terminated C strings and callback pointers must uphold
/// LibTIFF client I/O contracts.
#[no_mangle]
pub unsafe extern "C" fn TIFFClientOpen(
    name: *const c_char,
    mode: *const c_char,
    clientdata: ThandleT,
    readproc: TIFFReadWriteProc,
    writeproc: TIFFReadWriteProc,
    seekproc: TIFFSeekProc,
    closeproc: TIFFCloseProc,
    sizeproc: TIFFSizeProc,
    mapproc: TIFFMapFileProc,
    unmapproc: TIFFUnmapFileProc,
) -> *mut TiffHandle {
    // SAFETY: Null options are permitted by `TIFFClientOpenExt`.
    unsafe {
        TIFFClientOpenExt(
            name, mode, clientdata, readproc, writeproc, seekproc, closeproc, sizeproc, mapproc,
            unmapproc, null_mut(),
        )
    }
}

/// C ABI `TIFFClientOpenExt`: opens a callback-backed TIFF stream with `TIFFOpenOptions`.
///
/// # Safety
///
/// `name`, `mode`, callback pointers, and optional `opts` must uphold LibTIFF contracts.
#[no_mangle]
pub unsafe extern "C" fn TIFFClientOpenExt(
    name: *const c_char,
    mode: *const c_char,
    clientdata: ThandleT,
    readproc: TIFFReadWriteProc,
    writeproc: TIFFReadWriteProc,
    seekproc: TIFFSeekProc,
    closeproc: TIFFCloseProc,
    sizeproc: TIFFSizeProc,
    mapproc: TIFFMapFileProc,
    unmapproc: TIFFUnmapFileProc,
    opts: *mut CTiffOpenOptions,
) -> *mut TiffHandle {
    ffi_guard_ptr(|| {
        // SAFETY: Delegates to `open_client_internal` matching upstream `tif_fd = 0`.
        unsafe {
            open_client_internal(
                name, mode, clientdata, 0, readproc, writeproc, seekproc, closeproc, sizeproc,
                mapproc, unmapproc, opts,
            )
        }
    })
}

unsafe fn teardown_handle(tif: *mut TiffHandle, invoke_close: bool) {
    if tif.is_null() {
        return;
    }
    // SAFETY: Caller passes exclusive ownership of `tif` for final destruction.
    let handle = unsafe { &*tif };
    let mut pipe_opt = handle.pipe.borrow_mut().take();
    if let Some(pipe) = pipe_opt.as_mut() {
        if handle.raw_mode_int.get() != 0 {
            if let Err(err) = pipe.flush() {
                handle.emit_error("TIFFFlush", &err);
            }
        }
        pipe.free_directory();
        if !invoke_close {
            if let Ok(doc) = pipe.doc_mut() {
                doc.cleanup_disarm();
            }
        }
    }
    drop(pipe_opt);
    // SAFETY: Reclaims the heap allocation created in `open_client_internal`.
    drop(unsafe { Box::from_raw(tif) });
}

/// C ABI `TIFFCleanup`: flushes writable streams and releases the handle WITHOUT invoking client
/// `closeproc` or closing wrapped POSIX `fd`.
///
/// # Safety
///
/// If non-null, `tif` must point to a live handle and must not be used after return.
#[no_mangle]
pub unsafe extern "C" fn TIFFCleanup(tif: *mut TiffHandle) {
    ffi_guard_void(|| {
        // SAFETY: Teardown frees `tif` with `close` disarmed.
        unsafe { teardown_handle(tif, false) };
    });
}

/// C ABI `TIFFClose`: flushes writable streams, closes the underlying stream via `closeproc`/`fd`,
/// and frees `tif`.
///
/// # Safety
///
/// If non-null, `tif` must point to a live handle and must not be used after return.
#[no_mangle]
pub unsafe extern "C" fn TIFFClose(tif: *mut TiffHandle) {
    ffi_guard_void(|| {
        // SAFETY: Teardown frees `tif` with `close` armed.
        unsafe { teardown_handle(tif, true) };
    });
}

/// C ABI `TIFFFlush`: flushes buffered pixel data, dirty directory metadata, and I/O buffers.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFFlush(tif: *mut TiffHandle) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return 0;
        };
        if handle.raw_mode_int.get() == 0 {
            return 1;
        }
        let res = {
            let mut pipe_ref = handle.pipe.borrow_mut();
            let Some(pipe) = pipe_ref.as_mut() else {
                return 0;
            };
            pipe.flush()
        };
        match res {
            Ok(()) => 1,
            Err(err) => {
                handle.emit_error("TIFFFlush", &err);
                0
            }
        }
    })
}

/// C ABI `TIFFFlushData`: flushes dirty scanline writes and calls codec `post_encode()`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFFlushData(tif: *mut TiffHandle) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return 0;
        };
        let res = {
            let mut pipe_ref = handle.pipe.borrow_mut();
            let Some(pipe) = pipe_ref.as_mut() else {
                return 0;
            };
            pipe.flush_data()
        };
        match res {
            Ok(()) => 1,
            Err(err) => {
                handle.emit_error("TIFFFlushData", &err);
                0
            }
        }
    })
}

/// C ABI `TIFFSetWriteOffset`: overrides the next strile/data write offset cursor.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFSetWriteOffset(tif: *mut TiffHandle, off: ToffT) {
    ffi_guard_void(|| {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return;
        };
        let mut pipe_ref = handle.pipe.borrow_mut();
        if let Some(pipe) = pipe_ref.as_mut() {
            if let Ok(doc) = pipe.doc_mut() {
                doc.set_write_offset(off);
            }
        }
    });
}

// =========================================================================
// Handle Accessors & Mutators
// =========================================================================

/// C ABI `TIFFFileName`: returns the current filename pointer.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFFileName(tif: *mut TiffHandle) -> *const c_char {
    ffi_guard_const_ptr(|| {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return null();
        };
        handle.filename_ptr()
    })
}

/// C ABI `TIFFSetFileName`: sets the handle filename and returns the previous filename pointer.
///
/// # Safety
///
/// `tif` must be a valid [`TiffHandle`] (or null) and `name` must be a valid NUL-terminated C
/// string (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFSetFileName(
    tif: *mut TiffHandle,
    name: *const c_char,
) -> *const c_char {
    ffi_guard_const_ptr(|| {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return null();
        };
        if name.is_null() {
            return null();
        }
        // SAFETY: Caller guarantees non-null `name` is NUL-terminated.
        let cstr = unsafe { CStr::from_ptr(name) };
        let prev = handle.set_filename(cstr);
        if let Ok(mut pipe_ref) = handle.pipe.try_borrow_mut() {
            if let Some(pipe) = pipe_ref.as_mut() {
                if let Ok(doc) = pipe.doc_mut() {
                    doc.set_file_name(cstr.to_string_lossy());
                }
            }
        }
        prev
    })
}

/// C ABI `TIFFFileno`: returns the stored POSIX file descriptor (`0` on `TIFFClientOpen`).
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null, returning `-1`).
#[no_mangle]
pub unsafe extern "C" fn TIFFFileno(tif: *mut TiffHandle) -> c_int {
    ffi_guard_val(-1, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return -1;
        };
        handle.fileno.get()
    })
}

/// C ABI `TIFFSetFileno`: sets the stored file descriptor and returns the previous descriptor.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFSetFileno(tif: *mut TiffHandle, fd: c_int) -> c_int {
    ffi_guard_val(-1, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return -1;
        };
        handle.fileno.replace(fd)
    })
}

/// C ABI `TIFFClientdata`: returns the client I/O handle (`thandle_t`).
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFClientdata(tif: *mut TiffHandle) -> ThandleT {
    ffi_guard_ptr(|| {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return null_mut();
        };
        handle.clientdata.load(Ordering::Acquire) as ThandleT
    })
}

/// C ABI `TIFFSetClientdata`: updates client I/O handle and returns previous `thandle_t`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFSetClientdata(
    tif: *mut TiffHandle,
    newvalue: ThandleT,
) -> ThandleT {
    ffi_guard_ptr(|| {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return null_mut();
        };
        let next = newvalue as usize;
        let prev = handle.clientdata.swap(next, Ordering::AcqRel);
        if let Ok(mut pipe_ref) = handle.pipe.try_borrow_mut() {
            if let Some(pipe) = pipe_ref.as_mut() {
                if let Ok(doc) = pipe.doc_mut() {
                    doc.set_clientdata_token(next);
                }
            }
        }
        prev as ThandleT
    })
}

/// C ABI `TIFFGetClientInfo`: retrieves named client-info pointer associated with `tif`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null) and `name` to a valid C string (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFGetClientInfo(
    tif: *mut TiffHandle,
    name: *const c_char,
) -> *mut c_void {
    ffi_guard_ptr(|| {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return null_mut();
        };
        if name.is_null() {
            return null_mut();
        }
        // SAFETY: Caller guarantees non-null `name` is NUL-terminated.
        handle.get_client_info(unsafe { CStr::from_ptr(name) })
    })
}

/// C ABI `TIFFSetClientInfo`: stores or replaces a named client-info pointer on `tif`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null) and `name` to a valid C string (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFSetClientInfo(
    tif: *mut TiffHandle,
    data: *mut c_void,
    name: *const c_char,
) {
    ffi_guard_void(|| {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return;
        };
        if name.is_null() {
            return;
        }
        // SAFETY: Caller guarantees non-null `name` is NUL-terminated.
        handle.set_client_info(data, unsafe { CStr::from_ptr(name) });
    });
}

/// C ABI `TIFFGetMode`: returns POSIX open mode (`O_RDONLY = 0` or `O_RDWR = 2`).
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFGetMode(tif: *mut TiffHandle) -> c_int {
    ffi_guard_val(-1, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return -1;
        };
        handle.raw_mode_int.get()
    })
}

/// C ABI `TIFFSetMode`: sets POSIX open mode and returns the previous value.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFSetMode(tif: *mut TiffHandle, mode: c_int) -> c_int {
    ffi_guard_val(-1, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return -1;
        };
        handle.raw_mode_int.replace(mode)
    })
}

/// C ABI `TIFFGetReadProc`: returns the read callback pointer stored on `tif`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFGetReadProc(tif: *mut TiffHandle) -> TIFFReadWriteProc {
    ffi_guard_val(None, || {
        // SAFETY: Null check precedes dereference.
        unsafe { handle_ref(tif) }.and_then(|h| h.procs.get().read_proc)
    })
}

/// C ABI `TIFFGetWriteProc`: returns the write callback pointer stored on `tif`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFGetWriteProc(tif: *mut TiffHandle) -> TIFFReadWriteProc {
    ffi_guard_val(None, || {
        // SAFETY: Null check precedes dereference.
        unsafe { handle_ref(tif) }.and_then(|h| h.procs.get().write_proc)
    })
}

/// C ABI `TIFFGetSeekProc`: returns the seek callback pointer stored on `tif`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFGetSeekProc(tif: *mut TiffHandle) -> TIFFSeekProc {
    ffi_guard_val(None, || {
        // SAFETY: Null check precedes dereference.
        unsafe { handle_ref(tif) }.and_then(|h| h.procs.get().seek_proc)
    })
}

/// C ABI `TIFFGetCloseProc`: returns the close callback pointer stored on `tif`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFGetCloseProc(tif: *mut TiffHandle) -> TIFFCloseProc {
    ffi_guard_val(None, || {
        // SAFETY: Null check precedes dereference.
        unsafe { handle_ref(tif) }.and_then(|h| h.procs.get().close_proc)
    })
}

/// C ABI `TIFFGetSizeProc`: returns the size callback pointer stored on `tif`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFGetSizeProc(tif: *mut TiffHandle) -> TIFFSizeProc {
    ffi_guard_val(None, || {
        // SAFETY: Null check precedes dereference.
        unsafe { handle_ref(tif) }.and_then(|h| h.procs.get().size_proc)
    })
}

/// C ABI `TIFFGetMapFileProc`: returns the file-map callback pointer stored on `tif`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFGetMapFileProc(tif: *mut TiffHandle) -> TIFFMapFileProc {
    ffi_guard_val(None, || {
        // SAFETY: Null check precedes dereference.
        unsafe { handle_ref(tif) }.and_then(|h| h.procs.get().map_proc)
    })
}

/// C ABI `TIFFGetUnmapFileProc`: returns the file-unmap callback pointer stored on `tif`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFGetUnmapFileProc(tif: *mut TiffHandle) -> TIFFUnmapFileProc {
    ffi_guard_val(None, || {
        // SAFETY: Null check precedes dereference.
        unsafe { handle_ref(tif) }.and_then(|h| h.procs.get().unmap_proc)
    })
}

// =========================================================================
// Flags & Cursors
// =========================================================================

unsafe fn query_doc_flag(tif: *mut TiffHandle, f: fn(&TiffDocument) -> bool) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return 0;
        };
        let pipe_ref = handle.pipe.borrow();
        let Some(pipe) = pipe_ref.as_ref() else {
            return 0;
        };
        c_int::from(f(pipe.doc()))
    })
}

/// C ABI `TIFFIsTiled`: returns `1` if the active IFD uses tiles, else `0`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFIsTiled(tif: *mut TiffHandle) -> c_int {
    // SAFETY: Validated inside `query_doc_flag`.
    unsafe { query_doc_flag(tif, TiffDocument::is_tiled) }
}

/// C ABI `TIFFIsByteSwapped`: returns `1` if stream byte order differs from host endianness.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFIsByteSwapped(tif: *mut TiffHandle) -> c_int {
    // SAFETY: Validated inside `query_doc_flag`.
    unsafe { query_doc_flag(tif, TiffDocument::is_byte_swapped) }
}

/// C ABI `TIFFIsUpSampled`: returns `1` if the active codec upsamples chroma data.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFIsUpSampled(tif: *mut TiffHandle) -> c_int {
    // SAFETY: Validated inside `query_doc_flag`.
    unsafe { query_doc_flag(tif, TiffDocument::is_upsampled) }
}

/// C ABI `TIFFIsMSB2LSB`: returns `1` if effective bit fill order is MSB-to-LSB.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFIsMSB2LSB(tif: *mut TiffHandle) -> c_int {
    // SAFETY: Validated inside `query_doc_flag`.
    unsafe { query_doc_flag(tif, TiffDocument::is_msb2lsb) }
}

/// C ABI `TIFFIsBigEndian`: returns `1` if container endianness is big-endian (`'MM'`).
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFIsBigEndian(tif: *mut TiffHandle) -> c_int {
    // SAFETY: Validated inside `query_doc_flag`.
    unsafe { query_doc_flag(tif, TiffDocument::is_big_endian) }
}

/// C ABI `TIFFIsBigTIFF`: returns `1` if container uses BigTIFF 64-bit offsets.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFIsBigTIFF(tif: *mut TiffHandle) -> c_int {
    // SAFETY: Validated inside `query_doc_flag`.
    unsafe { query_doc_flag(tif, TiffDocument::is_big_tiff) }
}

/// C ABI `TIFFCurrentRow`: returns the current scanline row cursor.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFCurrentRow(tif: *mut TiffHandle) -> u32 {
    ffi_guard_val(u32::MAX, || {
        // SAFETY: Null check precedes dereference.
        unsafe { handle_ref(tif) }.map_or(u32::MAX, |h| h.cur_row.get())
    })
}

/// C ABI `TIFFCurrentStrip`: returns the current strip cursor.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFCurrentStrip(tif: *mut TiffHandle) -> u32 {
    ffi_guard_val(u32::MAX, || {
        // SAFETY: Null check precedes dereference.
        unsafe { handle_ref(tif) }.map_or(u32::MAX, |h| h.cur_strip.get())
    })
}

/// C ABI `TIFFCurrentTile`: returns the current tile cursor.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFCurrentTile(tif: *mut TiffHandle) -> u32 {
    ffi_guard_val(u32::MAX, || {
        // SAFETY: Null check precedes dereference.
        unsafe { handle_ref(tif) }.map_or(u32::MAX, |h| h.cur_tile.get())
    })
}

// =========================================================================
// Geometry & Sizing
// =========================================================================

unsafe fn with_pipe_u64(
    tif: *mut TiffHandle,
    module: &str,
    f: &mut dyn FnMut(&TiffPipeline) -> TiffResult<u64>,
) -> u64 {
    ffi_guard_val(0, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return 0;
        };
        let pipe_ref = handle.pipe.borrow();
        let Some(pipe) = pipe_ref.as_ref() else {
            return 0;
        };
        match f(pipe) {
            Ok(v) => v,
            Err(err) => {
                handle.emit_error(module, &err);
                0
            }
        }
    })
}

unsafe fn size64_to_ssize(tif: *mut TiffHandle, module: &str, val: u64) -> TmsizeT {
    if val == 0 {
        return 0;
    }
    match cast_u64_to_ssize(val, module) {
        Ok(s) => s,
        Err(err) => {
            // SAFETY: Null check precedes dereference.
            if let Some(handle) = unsafe { handle_ref(tif) } {
                handle.emit_error(module, &err);
            }
            0
        }
    }
}

fn pipe_vstrip_size64(pipe: &TiffPipeline, nrows: u32, module: &str) -> TiffResult<u64> {
    if nrows == 0 {
        return Ok(0);
    }
    let geom = pipe.doc().geometry()?;
    let upsampled = pipe.doc().is_upsampled();
    let base_scan = geom.scanline_size64_upsampled(upsampled)?;
    let eff_scan = pipe.scanline_size64()?;
    if eff_scan == base_scan {
        geom.vstrip_size64_upsampled(nrows, upsampled)
    } else {
        multiply_64(u64::from(nrows), eff_scan, module)
    }
}

fn pipe_tile_row_size64(pipe: &TiffPipeline) -> TiffResult<u64> {
    let geom = pipe.doc().geometry()?;
    let upsampled = pipe.doc().is_upsampled();
    let base_tile = geom.tile_size64_upsampled(upsampled)?;
    let eff_tile = pipe.tile_size64()?;
    if eff_tile == base_tile {
        geom.tile_row_size64()
    } else {
        let tl = geom.tile_length.min(geom.length);
        let dz = geom.image_depth.max(1);
        let td = geom.tile_depth.min(dz);
        let rows = u64::from(tl).saturating_mul(u64::from(td)).max(1);
        Ok(eff_tile / rows)
    }
}

fn pipe_vtile_size64(pipe: &TiffPipeline, nrows: u32, module: &str) -> TiffResult<u64> {
    if nrows == 0 {
        return Ok(0);
    }
    let geom = pipe.doc().geometry()?;
    let upsampled = pipe.doc().is_upsampled();
    let base_tile = geom.tile_size64_upsampled(upsampled)?;
    let eff_tile = pipe.tile_size64()?;
    if eff_tile == base_tile {
        geom.vtile_size64_upsampled(nrows, upsampled)
    } else {
        let row_bytes = pipe_tile_row_size64(pipe)?;
        multiply_64(u64::from(nrows), row_bytes, module)
    }
}

/// C ABI `TIFFScanlineSize64`: returns bytes per scanline accounting for codec formatting.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFScanlineSize64(tif: *mut TiffHandle) -> u64 {
    // SAFETY: Validated inside `with_pipe_u64`.
    unsafe { with_pipe_u64(tif, "TIFFScanlineSize64", &mut |p| p.scanline_size64()) }
}

/// C ABI `TIFFScanlineSize`: returns `tmsize_t` bytes per scanline (`0` on error/overflow).
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFScanlineSize(tif: *mut TiffHandle) -> TmsizeT {
    ffi_guard_val(0, || {
        // SAFETY: Validated inside `TIFFScanlineSize64`.
        let sz = unsafe { TIFFScanlineSize64(tif) };
        // SAFETY: Null check inside `size64_to_ssize`.
        unsafe { size64_to_ssize(tif, "TIFFScanlineSize", sz) }
    })
}

/// C ABI `TIFFRasterScanlineSize64`: returns un-upsampled raster scanline bytes.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFRasterScanlineSize64(tif: *mut TiffHandle) -> u64 {
    // SAFETY: Validated inside `with_pipe_u64`.
    unsafe {
        with_pipe_u64(tif, "TIFFRasterScanlineSize64", &mut |p| {
            p.doc().geometry().and_then(|g| g.raster_scanline_size64())
        })
    }
}

/// C ABI `TIFFRasterScanlineSize`: returns `tmsize_t` raster scanline size.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFRasterScanlineSize(tif: *mut TiffHandle) -> TmsizeT {
    ffi_guard_val(0, || {
        // SAFETY: Validated inside `TIFFRasterScanlineSize64`.
        let sz = unsafe { TIFFRasterScanlineSize64(tif) };
        // SAFETY: Null check inside `size64_to_ssize`.
        unsafe { size64_to_ssize(tif, "TIFFRasterScanlineSize", sz) }
    })
}

/// C ABI `TIFFStripSize64`: returns nominal decoded strip byte size.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFStripSize64(tif: *mut TiffHandle) -> u64 {
    // SAFETY: Validated inside `with_pipe_u64`.
    unsafe { with_pipe_u64(tif, "TIFFStripSize64", &mut |p| p.strip_size64()) }
}

/// C ABI `TIFFStripSize`: returns `tmsize_t` nominal decoded strip size.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFStripSize(tif: *mut TiffHandle) -> TmsizeT {
    ffi_guard_val(0, || {
        // SAFETY: Validated inside `TIFFStripSize64`.
        let sz = unsafe { TIFFStripSize64(tif) };
        // SAFETY: Null check inside `size64_to_ssize`.
        unsafe { size64_to_ssize(tif, "TIFFStripSize", sz) }
    })
}

/// C ABI `TIFFVStripSize64`: returns byte size of a strip containing `nrows` rows.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFVStripSize64(tif: *mut TiffHandle, nrows: u32) -> u64 {
    // SAFETY: Validated inside `with_pipe_u64`.
    unsafe {
        with_pipe_u64(tif, "TIFFVStripSize64", &mut |p| {
            pipe_vstrip_size64(p, nrows, "TIFFVStripSize64")
        })
    }
}

/// C ABI `TIFFVStripSize`: returns `tmsize_t` byte size of `nrows` strip rows.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFVStripSize(tif: *mut TiffHandle, nrows: u32) -> TmsizeT {
    ffi_guard_val(0, || {
        // SAFETY: Validated inside `TIFFVStripSize64`.
        let sz = unsafe { TIFFVStripSize64(tif, nrows) };
        // SAFETY: Null check inside `size64_to_ssize`.
        unsafe { size64_to_ssize(tif, "TIFFVStripSize", sz) }
    })
}

/// C ABI `TIFFRawStripSize64`: returns stored byte count for `strip`, or `u64::MAX` on error/zero.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFRawStripSize64(tif: *mut TiffHandle, strip: u32) -> u64 {
    ffi_guard_val(u64::MAX, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return u64::MAX;
        };
        let res = {
            let mut pipe_ref = handle.pipe.borrow_mut();
            let Some(pipe) = pipe_ref.as_mut() else {
                return u64::MAX;
            };
            pipe.doc_mut()
                .and_then(|doc| doc.get_strile_byte_count_with_err(strip))
        };
        match res {
            Ok(0) => {
                handle.emit_diag(&Diagnostic::error(
                    "TIFFRawStripSize64",
                    "%lu: Invalid strip byte count, strip %lu",
                    vec![DiagArg::U64(0), DiagArg::U32(strip)],
                ));
                u64::MAX
            }
            Ok(cnt) => cnt,
            Err(err) => {
                handle.emit_error("TIFFRawStripSize64", &err);
                u64::MAX
            }
        }
    })
}

/// C ABI `TIFFRawStripSize`: returns `tmsize_t` raw strip byte count, `-1` on invalid count, `0` on
/// overflow.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFRawStripSize(tif: *mut TiffHandle, strip: u32) -> TmsizeT {
    ffi_guard_val(-1, || {
        // SAFETY: Validated inside `TIFFRawStripSize64`.
        let m = unsafe { TIFFRawStripSize64(tif, strip) };
        if m == u64::MAX {
            return -1;
        }
        // SAFETY: Null check inside `size64_to_ssize`.
        unsafe { size64_to_ssize(tif, "TIFFRawStripSize", m) }
    })
}

/// C ABI `TIFFTileRowSize64`: returns byte size of one row within a tile.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFTileRowSize64(tif: *mut TiffHandle) -> u64 {
    // SAFETY: Validated inside `with_pipe_u64`.
    unsafe { with_pipe_u64(tif, "TIFFTileRowSize64", &mut pipe_tile_row_size64) }
}

/// C ABI `TIFFTileRowSize`: returns `tmsize_t` tile row byte size.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFTileRowSize(tif: *mut TiffHandle) -> TmsizeT {
    ffi_guard_val(0, || {
        // SAFETY: Validated inside `TIFFTileRowSize64`.
        let sz = unsafe { TIFFTileRowSize64(tif) };
        // SAFETY: Null check inside `size64_to_ssize`.
        unsafe { size64_to_ssize(tif, "TIFFTileRowSize", sz) }
    })
}

/// C ABI `TIFFTileSize64`: returns full decoded tile byte size.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFTileSize64(tif: *mut TiffHandle) -> u64 {
    // SAFETY: Validated inside `with_pipe_u64`.
    unsafe { with_pipe_u64(tif, "TIFFTileSize64", &mut |p| p.tile_size64()) }
}

/// C ABI `TIFFTileSize`: returns `tmsize_t` full decoded tile byte size.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFTileSize(tif: *mut TiffHandle) -> TmsizeT {
    ffi_guard_val(0, || {
        // SAFETY: Validated inside `TIFFTileSize64`.
        let sz = unsafe { TIFFTileSize64(tif) };
        // SAFETY: Null check inside `size64_to_ssize`.
        unsafe { size64_to_ssize(tif, "TIFFTileSize", sz) }
    })
}

/// C ABI `TIFFVTileSize64`: returns byte size of `nrows` rows within a tile.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFVTileSize64(tif: *mut TiffHandle, nrows: u32) -> u64 {
    // SAFETY: Validated inside `with_pipe_u64`.
    unsafe {
        with_pipe_u64(tif, "TIFFVTileSize64", &mut |p| {
            pipe_vtile_size64(p, nrows, "TIFFVTileSize64")
        })
    }
}

/// C ABI `TIFFVTileSize`: returns `tmsize_t` byte size of `nrows` rows within a tile.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFVTileSize(tif: *mut TiffHandle, nrows: u32) -> TmsizeT {
    ffi_guard_val(0, || {
        // SAFETY: Validated inside `TIFFVTileSize64`.
        let sz = unsafe { TIFFVTileSize64(tif, nrows) };
        // SAFETY: Null check inside `size64_to_ssize`.
        unsafe { size64_to_ssize(tif, "TIFFVTileSize", sz) }
    })
}

unsafe fn geometry_u32_op(
    tif: *mut TiffHandle,
    module: &str,
    f: &mut dyn FnMut(&TiffPipeline) -> TiffResult<u32>,
) -> u32 {
    ffi_guard_val(0, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return 0;
        };
        let pipe_ref = handle.pipe.borrow();
        let Some(pipe) = pipe_ref.as_ref() else {
            return 0;
        };
        match f(pipe) {
            Ok(v) => v,
            Err(err) => {
                handle.emit_error(module, &err);
                0
            }
        }
    })
}

/// C ABI `TIFFDefaultStripSize`: returns default `RowsPerStrip` targeting ~8 KiB strips.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFDefaultStripSize(tif: *mut TiffHandle, request: u32) -> u32 {
    // SAFETY: Validated inside `geometry_u32_op`.
    unsafe {
        geometry_u32_op(tif, "TIFFDefaultStripSize", &mut |p| {
            p.default_strip_size(request)
        })
    }
}

/// C ABI `TIFFDefaultTileSize`: computes aligned default tile `(tw, th)` extents.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null); non-null `tw` and `th` must be writable.
#[no_mangle]
pub unsafe extern "C" fn TIFFDefaultTileSize(
    tif: *mut TiffHandle,
    tw: *mut u32,
    th: *mut u32,
) {
    ffi_guard_void(|| {
        if tw.is_null() || th.is_null() {
            return;
        }
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return;
        };
        let pipe_ref = handle.pipe.borrow();
        let Some(pipe) = pipe_ref.as_ref() else {
            return;
        };
        // SAFETY: Caller guarantees `tw` and `th` point to valid readable/writable `u32` values.
        let (in_w, in_h) = unsafe { (*tw, *th) };
        match pipe.default_tile_size(in_w, in_h) {
            Ok((out_w, out_h)) => {
                // SAFETY: Caller guarantees `tw` and `th` are writable.
                unsafe {
                    *tw = out_w;
                    *th = out_h;
                }
            }
            Err(err) => handle.emit_error("TIFFDefaultTileSize", &err),
        }
    });
}

/// C ABI `TIFFComputeStrip`: maps `(row, sample)` to zero-based strip index.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFComputeStrip(
    tif: *mut TiffHandle,
    row: u32,
    sample: u16,
) -> u32 {
    // SAFETY: Validated inside `geometry_u32_op`.
    unsafe {
        geometry_u32_op(tif, "TIFFComputeStrip", &mut |p| {
            p.doc().geometry().and_then(|g| g.compute_strip(row, sample))
        })
    }
}

/// C ABI `TIFFNumberOfStrips`: returns strip count for the active IFD, or `0` on error.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFNumberOfStrips(tif: *mut TiffHandle) -> u32 {
    // SAFETY: Validated inside `geometry_u32_op`.
    unsafe { geometry_u32_op(tif, "TIFFNumberOfStrips", &mut TiffPipeline::number_of_strips) }
}

/// C ABI `TIFFComputeTile`: maps `(x, y, z, sample)` to zero-based tile index.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFComputeTile(
    tif: *mut TiffHandle,
    x: u32,
    y: u32,
    z: u32,
    sample: u16,
) -> u32 {
    // SAFETY: Validated inside `geometry_u32_op`.
    unsafe {
        geometry_u32_op(tif, "TIFFComputeTile", &mut |p| {
            p.doc().geometry().and_then(|g| g.compute_tile(x, y, z, sample))
        })
    }
}

/// C ABI `TIFFCheckTile`: returns `1` if `(x, y, z, sample)` lies within image bounds, else `0`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFCheckTile(
    tif: *mut TiffHandle,
    x: u32,
    y: u32,
    z: u32,
    sample: u16,
) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return 0;
        };
        let pipe_ref = handle.pipe.borrow();
        let Some(pipe) = pipe_ref.as_ref() else {
            return 0;
        };
        match pipe.doc().geometry().and_then(|g| g.check_tile(x, y, z, sample)) {
            Ok(()) => 1,
            Err(err) => {
                handle.emit_error("TIFFCheckTile", &err);
                0
            }
        }
    })
}

/// C ABI `TIFFNumberOfTiles`: returns tile count for the active IFD, or `0` on error.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFNumberOfTiles(tif: *mut TiffHandle) -> u32 {
    // SAFETY: Validated inside `geometry_u32_op`.
    unsafe { geometry_u32_op(tif, "TIFFNumberOfTiles", &mut TiffPipeline::number_of_tiles) }
}

// =========================================================================
// Buffer Setup & Pixel / Raw Strile I/O
// =========================================================================

/// C ABI `TIFFReadBufferSetup`: validates requested raw read buffer parameters (pipeline manages
/// raw buffers internally).
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFReadBufferSetup(
    tif: *mut TiffHandle,
    bp: *mut c_void,
    size: TmsizeT,
) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return 0;
        };
        if handle.pipe.borrow().is_none() {
            return 0;
        }
        if bp.is_null() && size <= 0 {
            handle.emit_diag(&Diagnostic::error(
                "TIFFReadBufferSetup",
                "Invalid buffer size",
                vec![],
            ));
            return 0;
        }
        let limit = handle.open_opts.get().max_single_mem_alloc;
        if bp.is_null() && limit > 0 && size > 0 && (size as usize) > limit {
            handle.emit_diag(&Diagnostic::error(
                "TIFFReadBufferSetup",
                "Requested buffer size %lu exceeds MaxSingleMemAlloc %lu",
                vec![DiagArg::U64(size as u64), DiagArg::U64(limit as u64)],
            ));
            return 0;
        }
        1
    })
}

/// C ABI `TIFFWriteBufferSetup`: validates requested raw write buffer parameters (pipeline manages
/// raw buffers internally).
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFWriteBufferSetup(
    tif: *mut TiffHandle,
    bp: *mut c_void,
    size: TmsizeT,
) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return 0;
        };
        let pipe_ref = handle.pipe.borrow();
        let Some(pipe) = pipe_ref.as_ref() else {
            return 0;
        };
        if size < -1 || (bp.is_null() && size == 0) {
            handle.emit_diag(&Diagnostic::error(
                "TIFFWriteBufferSetup",
                "Invalid buffer size",
                vec![],
            ));
            return 0;
        }
        let eff_size = if size == -1 {
            let chunk = if pipe.doc().is_tiled() {
                pipe.tile_size64().unwrap_or(8192)
            } else {
                pipe.strip_size64().unwrap_or(8192)
            };
            chunk.saturating_add(chunk / 10).max(8192)
        } else {
            size as u64
        };
        let limit = handle.open_opts.get().max_single_mem_alloc;
        if bp.is_null() && limit > 0 && eff_size > (limit as u64) {
            handle.emit_diag(&Diagnostic::error(
                "TIFFWriteBufferSetup",
                "No space for output buffer",
                vec![],
            ));
            return 0;
        }
        1
    })
}

fn strip_rows_and_start(geom: &ImageGeometry, strip: u32) -> TiffResult<(u32, u32)> {
    let n_strips = geom.number_of_strips()?;
    if strip >= n_strips {
        return Err(TiffError::InvalidArgument {
            module: "TIFFReadEncodedStrip".into(),
            fmt: "Strip index out of range in %s",
        });
    }
    let per_plane = if geom.rows_per_strip == u32::MAX {
        1
    } else {
        geom.length.div_ceil(geom.rows_per_strip.max(1)).max(1)
    };
    let rps = if geom.rows_per_strip == 0 || geom.rows_per_strip == u32::MAX {
        geom.length
    } else {
        geom.rows_per_strip.min(geom.length)
    };
    let row_start = (strip % per_plane).saturating_mul(rps);
    let rows = geom.length.saturating_sub(row_start).min(rps);
    Ok((rows, row_start))
}

unsafe fn read_encoded_chunk_len(
    buf: *mut c_void,
    size: TmsizeT,
    nominal_u64: u64,
    module: &str,
) -> TiffResult<usize> {
    if buf.is_null() {
        return Err(TiffError::invalid_argument(
            module.to_owned(),
            "NULL buffer pointer in %s",
        ));
    }
    if size < -1 {
        return Err(TiffError::invalid_argument(
            module.to_owned(),
            "Invalid negative size in %s",
        ));
    }
    let nominal_ssize = cast_u64_to_ssize(nominal_u64, module)?;
    let target = if size == -1 {
        nominal_ssize as usize
    } else {
        (size as usize).min(nominal_ssize as usize)
    };
    Ok(target)
}

unsafe fn read_raw_strile_c(
    tif: *mut TiffHandle,
    strile: u32,
    buf: *mut c_void,
    size: TmsizeT,
    is_tiled: bool,
    module: &'static str,
) -> TmsizeT {
    ffi_guard_val(-1, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return -1;
        };
        if buf.is_null() || size < -1 || size == 0 {
            if buf.is_null() || size < -1 {
                let err = TiffError::invalid_argument(module, "Invalid buffer/size argument in %s");
                handle.emit_error(module, &err);
            }
            return -1;
        }
        let res: TiffResult<usize> = (|| {
            let mut pipe_ref = handle.pipe.borrow_mut();
            let Some(pipe) = pipe_ref.as_mut() else {
                return Err(TiffError::InvalidIfd("No active pipeline".into()));
            };
            if pipe.doc().is_tiled() != is_tiled {
                return Err(TiffError::InvalidIfd(
                    if is_tiled {
                        "Cannot read tiles from a stripped image"
                    } else {
                        "Cannot read strips from a tiled image"
                    }
                    .into(),
                ));
            }
            let n_striles = if is_tiled {
                pipe.number_of_tiles()
            } else {
                pipe.number_of_strips()
            }?;
            if strile >= n_striles {
                return Err(TiffError::InvalidArgument {
                    module: module.into(),
                    fmt: if is_tiled {
                        "Tile index out of range in %s"
                    } else {
                        "Strip index out of range in %s"
                    },
                });
            }
            let byte_count = pipe
                .doc_mut()
                .and_then(|doc| doc.get_strile_byte_count_with_err(strile))?;
            if byte_count == 0 {
                return Err(TiffError::Codec {
                    scheme: pipe.doc().codec_snapshot().compression,
                    message: format!("Invalid raw byte count 0 for strile {strile}"),
                });
            }
            let byte_count_ssize = cast_u64_to_ssize(byte_count, module)?;
            let byte_count_usize = byte_count_ssize as usize;
            let read_len = if size == -1 {
                byte_count_usize
            } else {
                (size as usize).min(byte_count_usize)
            };
            // SAFETY: Caller guarantees `buf` is writable for `read_len` bytes.
            let out = unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), read_len) };
            if read_len == byte_count_usize {
                if is_tiled {
                    pipe.read_raw_tile(strile, out)
                } else {
                    pipe.read_raw_strip(strile, out)
                }
            } else {
                let offset = pipe
                    .doc_mut()
                    .and_then(|doc| doc.get_strile_offset_with_err(strile))?;
                if offset == 0 {
                    return Ok(0);
                }
                let io_size = pipe.doc_mut().and_then(|doc| doc.io_size())?;
                let end = offset.saturating_add(read_len as u64);
                if offset > io_size || end > io_size {
                    return Err(TiffError::Io {
                        kind: std::io::ErrorKind::UnexpectedEof,
                        message: format!(
                            "Truncated strile {strile}: range {offset}..{end} exceeds stream length {io_size}"
                        ),
                    });
                }
                pipe.doc_mut().and_then(|doc| doc.read_raw_at(offset, out))?;
                Ok(read_len)
            }
        })();
        match res {
            Ok(n) => {
                if is_tiled {
                    handle.cur_tile.set(strile);
                } else {
                    handle.cur_strip.set(strile);
                }
                TmsizeT::try_from(n).unwrap_or(-1)
            }
            Err(err) => {
                handle.emit_error(module, &err);
                -1
            }
        }
    })
}

fn checked_chunk_usize(size_res: TiffResult<u64>, module: &str) -> TiffResult<usize> {
    let bytes = size_res?;
    cast_u64_to_ssize(bytes, module).map(|s| s as usize)
}

fn update_scanline_cursors(handle: &TiffHandle, pipe: &TiffPipeline, row: u32, sample: u16) {
    handle.cur_row.set(row.saturating_add(1));
    if let Ok(strip) = pipe.doc().geometry().and_then(|g| g.compute_strip(row, sample)) {
        handle.cur_strip.set(strip);
    }
}

fn update_tile_cursors(
    handle: &TiffHandle,
    pipe: &TiffPipeline,
    coords: (u32, u32, u32, u16),
) {
    let (x, y, z, s) = coords;
    if let Ok(idx) = pipe.doc().geometry().and_then(|g| g.compute_tile(x, y, z, s)) {
        handle.cur_tile.set(idx);
    }
}

/// C ABI `TIFFReadScanline`: decodes one uncompressed scanline `(row, sample)` into `buf`,
/// returning `1` on success and `-1` on failure.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null) and `buf` must be writable for at least
/// `TIFFScanlineSize(tif)` bytes.
#[no_mangle]
pub unsafe extern "C" fn TIFFReadScanline(
    tif: *mut TiffHandle,
    buf: *mut c_void,
    row: u32,
    sample: u16,
) -> c_int {
    ffi_guard_val(-1, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return -1;
        };
        if buf.is_null() {
            let err = TiffError::invalid_argument("TIFFReadScanline", "NULL buffer pointer in %s");
            handle.emit_error("TIFFReadScanline", &err);
            return -1;
        }
        let res = (|| -> TiffResult<()> {
            let mut pipe_ref = handle.pipe.borrow_mut();
            let Some(pipe) = pipe_ref.as_mut() else {
                return Err(TiffError::InvalidIfd("No active pipeline".into()));
            };
            let scan_len = checked_chunk_usize(pipe.scanline_size64(), "TIFFReadScanline")?;
            // SAFETY: Caller guarantees `buf` is writable for one full scanline (`scan_len` bytes).
            let out = unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), scan_len) };
            if let Err(err) = pipe.read_scanline(row, sample, out) {
                out.fill(0);
                return Err(err);
            }
            update_scanline_cursors(handle, pipe, row, sample);
            Ok(())
        })();
        match res {
            Ok(()) => 1,
            Err(err) => {
                handle.emit_error("TIFFReadScanline", &err);
                -1
            }
        }
    })
}

/// C ABI `TIFFWriteScanline`: writes one scanline `(row, sample)` from `buf`, returning `1` on
/// success and `-1` on failure.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null) and `buf` must be readable for at least
/// `TIFFScanlineSize(tif)` bytes.
#[no_mangle]
pub unsafe extern "C" fn TIFFWriteScanline(
    tif: *mut TiffHandle,
    buf: *mut c_void,
    row: u32,
    sample: u16,
) -> c_int {
    ffi_guard_val(-1, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return -1;
        };
        if buf.is_null() {
            let err = TiffError::invalid_argument("TIFFWriteScanline", "NULL buffer pointer in %s");
            handle.emit_error("TIFFWriteScanline", &err);
            return -1;
        }
        let res = (|| -> TiffResult<()> {
            let mut pipe_ref = handle.pipe.borrow_mut();
            let Some(pipe) = pipe_ref.as_mut() else {
                return Err(TiffError::InvalidIfd("No active pipeline".into()));
            };
            let scan_len = checked_chunk_usize(pipe.scanline_size64(), "TIFFWriteScanline")?;
            // SAFETY: Caller guarantees `buf` holds one readable scanline (`scan_len` bytes).
            let data = unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), scan_len) };
            pipe.write_scanline(row, sample, data)?;
            update_scanline_cursors(handle, pipe, row, sample);
            Ok(())
        })();
        match res {
            Ok(()) => 1,
            Err(err) => {
                handle.emit_error("TIFFWriteScanline", &err);
                -1
            }
        }
    })
}

/// C ABI `TIFFReadEncodedStrip`: reads and decodes `strip` into `buf` (full strip size when
/// `size == -1`, or truncated to `size` bytes), returning decoded byte count or `-1` on error.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null) and `buf` must be writable for at least
/// `size` bytes (or full decoded strip bytes when `size == -1`).
#[no_mangle]
pub unsafe extern "C" fn TIFFReadEncodedStrip(
    tif: *mut TiffHandle,
    strip: u32,
    buf: *mut c_void,
    size: TmsizeT,
) -> TmsizeT {
    ffi_guard_val(-1, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return -1;
        };
        let res = (|| -> TiffResult<(usize, u32)> {
            let mut pipe_ref = handle.pipe.borrow_mut();
            let Some(pipe) = pipe_ref.as_mut() else {
                return Err(TiffError::InvalidIfd("No active pipeline".into()));
            };
            if pipe.doc().is_tiled() {
                return Err(TiffError::InvalidIfd(
                    "Cannot read strips from a tiled image".into(),
                ));
            }
            let geom = pipe.doc().geometry()?;
            let (rows, row_start) = strip_rows_and_start(&geom, strip)?;
            let expected_u64 = pipe_vstrip_size64(pipe, rows, "TIFFReadEncodedStrip")?;
            // SAFETY: Caller guarantees `buf` writable for computed `target_len`.
            let target_len = unsafe {
                read_encoded_chunk_len(buf, size, expected_u64, "TIFFReadEncodedStrip")
            }?;
            // SAFETY: `buf` is non-null and `target_len <= expected_u64`.
            let out = unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), target_len) };
            match pipe.read_encoded_strip(strip, out) {
                Ok(n) => Ok((n, row_start)),
                Err(err) => {
                    out.fill(0);
                    Err(err)
                }
            }
        })();
        match res {
            Ok((n, row_start)) => {
                handle.cur_strip.set(strip);
                handle.cur_row.set(row_start);
                TmsizeT::try_from(n).unwrap_or(-1)
            }
            Err(err) => {
                handle.emit_error("TIFFReadEncodedStrip", &err);
                -1
            }
        }
    })
}

/// C ABI `TIFFReadRawStrip`: reads raw bytes of `strip` into `buf` (full `StripByteCounts[strip]`
/// when `size == -1`, or `size` bytes when `0 < size < bytecount`).
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null) and `buf` must be writable for at least
/// the read length.
#[no_mangle]
pub unsafe extern "C" fn TIFFReadRawStrip(
    tif: *mut TiffHandle,
    strip: u32,
    buf: *mut c_void,
    size: TmsizeT,
) -> TmsizeT {
    // SAFETY: Null/bounds checks happen inside `read_raw_strile_c`.
    unsafe { read_raw_strile_c(tif, strip, buf, size, false, "TIFFReadRawStrip") }
}

unsafe fn write_strile_c(
    tif: *mut TiffHandle,
    strile: u32,
    data: *mut c_void,
    cc: TmsizeT,
    is_tiled: bool,
    module: &'static str,
    f: fn(&mut TiffPipeline, u32, &[u8]) -> TiffResult<()>,
) -> TmsizeT {
    ffi_guard_val(-1, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return -1;
        };
        if data.is_null() || cc < 0 {
            let err = TiffError::invalid_argument(module, "Invalid buffer/size argument in %s");
            handle.emit_error(module, &err);
            return -1;
        }
        // SAFETY: Caller guarantees `data` is readable for `cc` bytes (`cc >= 0`).
        let slice = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), cc as usize) };
        let res = {
            let mut pipe_ref = handle.pipe.borrow_mut();
            let Some(pipe) = pipe_ref.as_mut() else {
                return -1;
            };
            f(pipe, strile, slice)
        };
        match res {
            Ok(()) => {
                if is_tiled {
                    handle.cur_tile.set(strile);
                } else {
                    handle.cur_strip.set(strile);
                }
                cc
            }
            Err(err) => {
                handle.emit_error(module, &err);
                -1
            }
        }
    })
}

/// C ABI `TIFFWriteEncodedStrip`: encodes and writes `cc` bytes from `data` to `strip`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null) and `data` must be readable for `cc` bytes.
#[no_mangle]
pub unsafe extern "C" fn TIFFWriteEncodedStrip(
    tif: *mut TiffHandle,
    strip: u32,
    data: *mut c_void,
    cc: TmsizeT,
) -> TmsizeT {
    // SAFETY: Null/size checks happen inside `write_strile_c`.
    unsafe {
        write_strile_c(
            tif,
            strip,
            data,
            cc,
            false,
            "TIFFWriteEncodedStrip",
            TiffPipeline::write_encoded_strip,
        )
    }
}

/// C ABI `TIFFWriteRawStrip`: writes `cc` raw bytes from `data` to `strip`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null) and `data` must be readable for `cc` bytes.
#[no_mangle]
pub unsafe extern "C" fn TIFFWriteRawStrip(
    tif: *mut TiffHandle,
    strip: u32,
    data: *mut c_void,
    cc: TmsizeT,
) -> TmsizeT {
    // SAFETY: Null/size checks happen inside `write_strile_c`.
    unsafe {
        write_strile_c(
            tif,
            strip,
            data,
            cc,
            false,
            "TIFFWriteRawStrip",
            TiffPipeline::write_raw_strip,
        )
    }
}

/// C ABI `TIFFReadEncodedTile`: reads and decodes `tile` into `buf` (full `TIFFTileSize` when
/// `size == -1`, or truncated to `size` bytes), returning decoded bytes or `-1` on error.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null) and `buf` must be writable for at least
/// the target read length.
#[no_mangle]
pub unsafe extern "C" fn TIFFReadEncodedTile(
    tif: *mut TiffHandle,
    tile: u32,
    buf: *mut c_void,
    size: TmsizeT,
) -> TmsizeT {
    ffi_guard_val(-1, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return -1;
        };
        let res = (|| -> TiffResult<usize> {
            let mut pipe_ref = handle.pipe.borrow_mut();
            let Some(pipe) = pipe_ref.as_mut() else {
                return Err(TiffError::InvalidIfd("No active pipeline".into()));
            };
            if !pipe.doc().is_tiled() {
                return Err(TiffError::InvalidIfd(
                    "Cannot read tiles from a stripped image".into(),
                ));
            }
            let n_tiles = pipe.number_of_tiles()?;
            if tile >= n_tiles {
                return Err(TiffError::InvalidArgument {
                    module: "TIFFReadEncodedTile".into(),
                    fmt: "Tile index out of range in %s",
                });
            }
            let tile_u64 = pipe.tile_size64()?;
            // SAFETY: Caller guarantees `buf` writable for computed `target_len`.
            let target_len =
                unsafe { read_encoded_chunk_len(buf, size, tile_u64, "TIFFReadEncodedTile") }?;
            // SAFETY: `buf` is non-null and `target_len <= tile_u64`.
            let out = unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), target_len) };
            match pipe.read_encoded_tile(tile, out) {
                Ok(n) => Ok(n),
                Err(err) => {
                    out.fill(0);
                    Err(err)
                }
            }
        })();
        match res {
            Ok(n) => {
                handle.cur_tile.set(tile);
                TmsizeT::try_from(n).unwrap_or(-1)
            }
            Err(err) => {
                handle.emit_error("TIFFReadEncodedTile", &err);
                -1
            }
        }
    })
}

/// C ABI `TIFFReadRawTile`: reads raw bytes of `tile` into `buf` (full `TileByteCounts[tile]` when
/// `size == -1`, or `size` bytes when `0 < size < bytecount`).
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null) and `buf` must be writable for the target
/// read length.
#[no_mangle]
pub unsafe extern "C" fn TIFFReadRawTile(
    tif: *mut TiffHandle,
    tile: u32,
    buf: *mut c_void,
    size: TmsizeT,
) -> TmsizeT {
    // SAFETY: Null/bounds checks happen inside `read_raw_strile_c`.
    unsafe { read_raw_strile_c(tif, tile, buf, size, true, "TIFFReadRawTile") }
}

/// C ABI `TIFFWriteEncodedTile`: encodes and writes `data` into `tile`, clamping `cc` (`-1` /
/// oversized) to nominal tile byte size per `tif_write.c`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null) and `data` must be readable for `cc` (or
/// `TIFFTileSize(tif)`) bytes.
#[no_mangle]
pub unsafe extern "C" fn TIFFWriteEncodedTile(
    tif: *mut TiffHandle,
    tile: u32,
    data: *mut c_void,
    cc: TmsizeT,
) -> TmsizeT {
    ffi_guard_val(-1, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return -1;
        };
        if data.is_null() || cc < -1 {
            let err = TiffError::invalid_argument(
                "TIFFWriteEncodedTile",
                "Invalid buffer/size argument in %s",
            );
            handle.emit_error("TIFFWriteEncodedTile", &err);
            return -1;
        }
        let res = (|| -> TiffResult<usize> {
            let mut pipe_ref = handle.pipe.borrow_mut();
            let Some(pipe) = pipe_ref.as_mut() else {
                return Err(TiffError::InvalidIfd("No active pipeline".into()));
            };
            let tile_usize = checked_chunk_usize(pipe.tile_size64(), "TIFFWriteEncodedTile")?;
            let tile_ssize = tile_usize as TmsizeT;
            let eff_cc = if cc < 1 || cc > tile_ssize {
                tile_usize
            } else {
                cc as usize
            };
            // SAFETY: Caller guarantees `data` readable for `eff_cc` bytes.
            let slice = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), eff_cc) };
            pipe.write_encoded_tile(tile, slice)?;
            Ok(eff_cc)
        })();
        match res {
            Ok(written) => {
                handle.cur_tile.set(tile);
                TmsizeT::try_from(written).unwrap_or(-1)
            }
            Err(err) => {
                handle.emit_error("TIFFWriteEncodedTile", &err);
                -1
            }
        }
    })
}

/// C ABI `TIFFWriteRawTile`: writes `cc` raw bytes from `data` to `tile`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null) and `data` must be readable for `cc` bytes.
#[no_mangle]
pub unsafe extern "C" fn TIFFWriteRawTile(
    tif: *mut TiffHandle,
    tile: u32,
    data: *mut c_void,
    cc: TmsizeT,
) -> TmsizeT {
    // SAFETY: Null/size checks happen inside `write_strile_c`.
    unsafe {
        write_strile_c(
            tif,
            tile,
            data,
            cc,
            true,
            "TIFFWriteRawTile",
            TiffPipeline::write_raw_tile,
        )
    }
}

/// C ABI `TIFFReadTile`: reads and decodes the tile covering spatial coordinate `(x, y, z, s)`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null) and `buf` must be writable for at least
/// `TIFFTileSize(tif)` bytes.
#[no_mangle]
pub unsafe extern "C" fn TIFFReadTile(
    tif: *mut TiffHandle,
    buf: *mut c_void,
    x: u32,
    y: u32,
    z: u32,
    s: u16,
) -> TmsizeT {
    ffi_guard_val(-1, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return -1;
        };
        if buf.is_null() {
            let err = TiffError::invalid_argument("TIFFReadTile", "NULL buffer pointer in %s");
            handle.emit_error("TIFFReadTile", &err);
            return -1;
        }
        let res = (|| -> TiffResult<usize> {
            let mut pipe_ref = handle.pipe.borrow_mut();
            let Some(pipe) = pipe_ref.as_mut() else {
                return Err(TiffError::InvalidIfd("No active pipeline".into()));
            };
            let tile_len = checked_chunk_usize(pipe.tile_size64(), "TIFFReadTile")?;
            // SAFETY: Caller guarantees `buf` is writable for `tile_len` bytes.
            let out = unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), tile_len) };
            let n = pipe.read_tile(x, y, z, s, out)?;
            update_tile_cursors(handle, pipe, (x, y, z, s));
            Ok(n)
        })();
        match res {
            Ok(n) => TmsizeT::try_from(n).unwrap_or(-1),
            Err(err) => {
                handle.emit_error("TIFFReadTile", &err);
                -1
            }
        }
    })
}

/// C ABI `TIFFWriteTile`: encodes and writes the tile covering spatial coordinate `(x, y, z, s)`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null) and `buf` must be readable for at least
/// `TIFFTileSize(tif)` bytes.
#[no_mangle]
pub unsafe extern "C" fn TIFFWriteTile(
    tif: *mut TiffHandle,
    buf: *mut c_void,
    x: u32,
    y: u32,
    z: u32,
    s: u16,
) -> TmsizeT {
    ffi_guard_val(-1, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return -1;
        };
        if buf.is_null() {
            let err = TiffError::invalid_argument("TIFFWriteTile", "NULL buffer pointer in %s");
            handle.emit_error("TIFFWriteTile", &err);
            return -1;
        }
        let res = (|| -> TiffResult<usize> {
            let mut pipe_ref = handle.pipe.borrow_mut();
            let Some(pipe) = pipe_ref.as_mut() else {
                return Err(TiffError::InvalidIfd("No active pipeline".into()));
            };
            let tile_len = checked_chunk_usize(pipe.tile_size64(), "TIFFWriteTile")?;
            // SAFETY: Caller guarantees `buf` is readable for `tile_len` bytes.
            let slice = unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), tile_len) };
            pipe.write_tile(x, y, z, s, slice)?;
            update_tile_cursors(handle, pipe, (x, y, z, s));
            Ok(tile_len)
        })();
        match res {
            Ok(written) => TmsizeT::try_from(written).unwrap_or(-1),
            Err(err) => {
                handle.emit_error("TIFFWriteTile", &err);
                -1
            }
        }
    })
}

/// C ABI `TIFFReadFromUserBuffer`: decodes caller-supplied raw `inbuf` for `strile` into
/// `outbuf`, returning `1` on success and `0` on failure.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`], `inbuf` must be mutable/readable for `insize`
/// bytes, and `outbuf` must be writable for `outsize` bytes.
#[no_mangle]
pub unsafe extern "C" fn TIFFReadFromUserBuffer(
    tif: *mut TiffHandle,
    strile: u32,
    inbuf: *mut c_void,
    insize: TmsizeT,
    outbuf: *mut c_void,
    outsize: TmsizeT,
) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return 0;
        };
        if inbuf.is_null() || outbuf.is_null() || insize < 0 || outsize < 0 {
            let err = TiffError::invalid_argument(
                "TIFFReadFromUserBuffer",
                "Invalid buffer/size argument in %s",
            );
            handle.emit_error("TIFFReadFromUserBuffer", &err);
            return 0;
        }
        // SAFETY: Caller guarantees `inbuf[..insize]` and `outbuf[..outsize]` are valid.
        let in_slice = unsafe { std::slice::from_raw_parts_mut(inbuf.cast::<u8>(), insize as usize) };
        // SAFETY: Same non-overlapping/writable caller guarantees on `outbuf`.
        let out_slice =
            unsafe { std::slice::from_raw_parts_mut(outbuf.cast::<u8>(), outsize as usize) };
        let res = {
            let mut pipe_ref = handle.pipe.borrow_mut();
            let Some(pipe) = pipe_ref.as_mut() else {
                return 0;
            };
            let tiled = pipe.doc().is_tiled();
            pipe.read_from_user_buffer(strile, in_slice, out_slice)
                .map(|_| tiled)
        };
        match res {
            Ok(tiled) => {
                if tiled {
                    handle.cur_tile.set(strile);
                } else {
                    handle.cur_strip.set(strile);
                }
                1
            }
            Err(err) => {
                handle.emit_error("TIFFReadFromUserBuffer", &err);
                0
            }
        }
    })
}

/// C ABI `TIFFGetMaxCompressionRatio`: returns the upper-bound compression expansion ratio for
/// the active codec (`1` for uncompressed `COMPRESSION_NONE`, `0` when unspecified).
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C" fn TIFFGetMaxCompressionRatio(tif: *mut TiffHandle) -> u64 {
    ffi_guard_val(0, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return 0;
        };
        let pipe_ref = handle.pipe.borrow();
        let Some(pipe) = pipe_ref.as_ref() else {
            return 0;
        };
        let snap = pipe.doc().codec_snapshot();
        let ratio = pipe.doc().codec_hooks().max_compression_ratio(&snap);
        if ratio > 0 {
            ratio
        } else if snap.compression == COMPRESSION_NONE {
            1
        } else {
            0
        }
    })
}
