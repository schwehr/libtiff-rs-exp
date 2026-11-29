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

//! TIFF Technical Note #2 JPEG compression codec (`COMPRESSION_JPEG = 7`) and shared
//! FFI bridge wrappers over `c_shim/jpeg_bridge.c` (`libjpeg-turbo` 8-bit).

use std::ffi::{c_char, c_int, CStr};
use std::fmt;
use std::ptr::{self, NonNull};

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::tags::{
    COMPRESSION_JPEG, JPEGCOLORMODE_RAW, JPEGCOLORMODE_RGB, JPEGTABLESMODE_HUFF,
    JPEGTABLESMODE_QUANT, PHOTOMETRIC_MINISBLACK, PHOTOMETRIC_RGB, PHOTOMETRIC_SEPARATED,
    PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE, TIFFTAG_BITSPERSAMPLE,
    TIFFTAG_IMAGELENGTH, TIFFTAG_JPEGCOLORMODE, TIFFTAG_JPEGQUALITY, TIFFTAG_JPEGTABLES,
    TIFFTAG_JPEGTABLESMODE, TIFFTAG_PHOTOMETRIC, TIFFTAG_PLANARCONFIG, TIFFTAG_REFERENCEBLACKWHITE,
    TIFFTAG_SAMPLESPERPIXEL, TIFFTAG_YCBCRSUBSAMPLING,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, CodecIoContext};
use tiff_io::field::{codec_fields_for_scheme, FieldDescriptor};
use tiff_io::TagValue;

use crate::codec::{check_out_capacity, ChunkInfo, CompressionBombGuard, CompressionCodec, UserChunkLayout};

#[cfg(test)]
#[path = "jpeg_codec_tests.rs"]
mod jpeg_codec_tests;

pub(crate) const JPEG_DECODE_MODE_NATIVE: i32 = 0;
pub(crate) const JPEG_DECODE_MODE_RGB: i32 = 1;
pub(crate) const JPEG_DECODE_MODE_RAW_YCBCR: i32 = 2;

pub(crate) const JPEG_ENC_MODE_GRAY: i32 = 0;
pub(crate) const JPEG_ENC_MODE_RGB: i32 = 1;
pub(crate) const JPEG_ENC_MODE_YCBCR_FROM_RGB: i32 = 2;
pub(crate) const JPEG_ENC_MODE_RAW_YCBCR: i32 = 3;
pub(crate) const JPEG_ENC_MODE_CMYK: i32 = 4;
pub(crate) const JPEG_ENC_MODE_UNKNOWN: i32 = 5;

#[cfg(test)]
pub(crate) const LIBTIFF_RS_JPEG_WARN_SHORT_HEIGHT: u32 = 1;
#[cfg(test)]
pub(crate) const LIBTIFF_RS_JPEG_WARN_OVERTALL: u32 = 2;
#[cfg(test)]
pub(crate) const LIBTIFF_RS_JPEG_WARN_PREMATURE_EOF: u32 = 4;
#[cfg(test)]
pub(crate) const LIBTIFF_RS_JPEG_WARN_BENIGN: u32 = 8;

const ERR_BUF_LEN: usize = 256;
const MAX_FIXUP_PROBE_BYTES: usize = 65_536;

enum LibtiffRsJpegDecCtx {}
enum LibtiffRsJpegEncCtx {}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct LibtiffRsJpegHeader {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) num_components: i32,
    pub(crate) jpeg_color_space: i32,
    pub(crate) data_precision: i32,
    pub(crate) restart_interval: i32,
    pub(crate) saw_sof: i32,
    pub(crate) h_samp: [u8; 4],
    pub(crate) v_samp: [u8; 4],
    pub(crate) comp_id: [u8; 4],
    pub(crate) quant_tbl_no: [u8; 4],
    pub(crate) warn_flags: u32,
}

extern "C" {
    fn libtiff_rs_jpeg_bridge_abi_marker() -> c_int;

    #[cfg(test)]
    fn libtiff_rs_jpeg_free_buf(buf: *mut u8);

    fn libtiff_rs_jpeg_dec_ctx_new(err_buf: *mut c_char, err_cap: usize) -> *mut LibtiffRsJpegDecCtx;
    fn libtiff_rs_jpeg_dec_ctx_free(ctx: *mut LibtiffRsJpegDecCtx);
    fn libtiff_rs_jpeg_dec_ctx_load_tables(
        ctx: *mut LibtiffRsJpegDecCtx,
        tables: *const u8,
        tables_len: usize,
        max_mem_bytes: i64,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> c_int;
    fn libtiff_rs_jpeg_dec_ctx_decode(
        ctx: *mut LibtiffRsJpegDecCtx,
        input: *const u8,
        input_len: usize,
        expected_width: u32,
        expected_rows: u32,
        expected_components: i32,
        decode_mode: i32,
        allow_no_eoi: i32,
        allow_overtall: i32,
        max_mem_bytes: i64,
        out: *mut u8,
        out_len: usize,
        out_written: *mut usize,
        out_hdr: *mut LibtiffRsJpegHeader,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> c_int;

    fn libtiff_rs_jpeg_enc_ctx_new(err_buf: *mut c_char, err_cap: usize) -> *mut LibtiffRsJpegEncCtx;
    fn libtiff_rs_jpeg_enc_ctx_free(ctx: *mut LibtiffRsJpegEncCtx);
    fn libtiff_rs_jpeg_enc_ctx_encode_tables(
        ctx: *mut LibtiffRsJpegEncCtx,
        quality: i32,
        tables_mode: i32,
        enc_mode: i32,
        components: i32,
        h_samp: i32,
        v_samp: i32,
        max_mem_bytes: i64,
        out_buf: *mut *const u8,
        out_len: *mut usize,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> c_int;
    fn libtiff_rs_jpeg_enc_ctx_encode(
        ctx: *mut LibtiffRsJpegEncCtx,
        input: *const u8,
        input_len: usize,
        width: u32,
        rows: u32,
        components: i32,
        enc_mode: i32,
        quality: i32,
        suppress_tables_mode: i32,
        h_samp: i32,
        v_samp: i32,
        restart_interval: i32,
        separate_plane_id: i32,
        cap_hint: usize,
        max_mem_bytes: i64,
        out_buf: *mut *const u8,
        out_len: *mut usize,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> c_int;

    fn libtiff_rs_jpeg_peek_header(
        tables: *const u8,
        tables_len: usize,
        input: *const u8,
        input_len: usize,
        max_mem_bytes: i64,
        out_hdr: *mut LibtiffRsJpegHeader,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> c_int;

    fn libtiff_rs_jpeg_decode(
        tables: *const u8,
        tables_len: usize,
        input: *const u8,
        input_len: usize,
        expected_width: u32,
        expected_rows: u32,
        expected_components: i32,
        decode_mode: i32,
        allow_no_eoi: i32,
        max_mem_bytes: i64,
        out: *mut u8,
        out_len: usize,
        out_written: *mut usize,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> c_int;

    #[cfg(test)]
    fn libtiff_rs_jpeg_encode_tables(
        quality: i32,
        tables_mode: i32,
        enc_mode: i32,
        components: i32,
        h_samp: i32,
        v_samp: i32,
        max_mem_bytes: i64,
        out_buf: *mut *mut u8,
        out_len: *mut usize,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> c_int;

    #[cfg(test)]
    fn libtiff_rs_jpeg_encode_image(
        input: *const u8,
        input_len: usize,
        width: u32,
        rows: u32,
        components: i32,
        enc_mode: i32,
        quality: i32,
        suppress_tables_mode: i32,
        h_samp: i32,
        v_samp: i32,
        restart_interval: i32,
        separate_plane_id: i32,
        max_mem_bytes: i64,
        out_buf: *mut *mut u8,
        out_len: *mut usize,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> c_int;
}

#[cfg(test)]
pub(crate) struct OwnedJpegBuf {
    ptr: *mut u8,
    len: usize,
}

#[cfg(test)]
impl OwnedJpegBuf {
    pub(crate) fn as_slice(&self) -> &[u8] {
        if self.ptr.is_null() || self.len == 0 {
            &[]
        } else {
            // SAFETY: `self.ptr` was allocated by `c_shim/jpeg_bridge.c` with `self.len` valid
            // initialized bytes and remains exclusively owned until `Drop`.
            unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
        }
    }
}

#[cfg(test)]
impl Drop for OwnedJpegBuf {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was returned by `libtiff_rs_jpeg_encode_*` from C `malloc`/`realloc`
            // and is freed once here via `libtiff_rs_jpeg_free_buf`.
            unsafe { libtiff_rs_jpeg_free_buf(self.ptr) };
            self.ptr = ptr::null_mut();
        }
    }
}

struct JpegDecCtxGuard {
    ptr: NonNull<LibtiffRsJpegDecCtx>,
}

// SAFETY: Each `LibtiffRsJpegDecCtx` owns an isolated libjpeg decompress struct and error state;
// access requires exclusive `&mut JpegDecCtxGuard`.
unsafe impl Send for JpegDecCtxGuard {}

impl Drop for JpegDecCtxGuard {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was returned by `libtiff_rs_jpeg_dec_ctx_new` and not yet freed.
        unsafe { libtiff_rs_jpeg_dec_ctx_free(self.ptr.as_ptr()) };
    }
}

impl JpegDecCtxGuard {
    fn new(scheme: u16) -> TiffResult<Self> {
        let mut err_buf = [0 as c_char; ERR_BUF_LEN];
        // SAFETY: `err_buf` points to valid stack memory of `ERR_BUF_LEN` bytes.
        let raw = unsafe { libtiff_rs_jpeg_dec_ctx_new(err_buf.as_mut_ptr(), ERR_BUF_LEN) };
        let ptr = NonNull::new(raw)
            .ok_or_else(|| c_codec_err(scheme, &err_buf, "failed to allocate JPEG decode context"))?;
        Ok(Self { ptr })
    }

    fn load_tables(
        &mut self,
        tables: Option<&[u8]>,
        max_mem_bytes: i64,
        scheme: u16,
    ) -> TiffResult<()> {
        let (t_ptr, t_len) = slice_ptr_len(tables);
        let mut err_buf = [0 as c_char; ERR_BUF_LEN];
        // SAFETY: `self.ptr` is an initialized `LibtiffRsJpegDecCtx` and `tables` is valid for
        // the call; libjpeg `longjmp` is trapped inside C.
        let rc = unsafe {
            libtiff_rs_jpeg_dec_ctx_load_tables(
                self.ptr.as_ptr(),
                t_ptr,
                t_len,
                max_mem_bytes,
                err_buf.as_mut_ptr(),
                ERR_BUF_LEN,
            )
        };
        if rc != 0 {
            return Err(c_codec_err(scheme, &err_buf, "JPEG tables load failed"));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn decode(
        &mut self,
        input: &[u8],
        expected_width: u32,
        expected_rows: u32,
        expected_components: i32,
        decode_mode: i32,
        allow_no_eoi: bool,
        allow_overtall: bool,
        max_mem_bytes: i64,
        out: &mut [u8],
        scheme: u16,
    ) -> TiffResult<(usize, LibtiffRsJpegHeader)> {
        let (i_ptr, i_len) = slice_ptr_len(Some(input));
        let mut written = 0_usize;
        let mut hdr = LibtiffRsJpegHeader::default();
        let mut err_buf = [0 as c_char; ERR_BUF_LEN];
        // SAFETY: `self.ptr` is valid, `input`/`out` point to valid Rust slices, and any C
        // `longjmp` stays strictly within `libtiff_rs_jpeg_dec_ctx_decode`.
        let rc = unsafe {
            libtiff_rs_jpeg_dec_ctx_decode(
                self.ptr.as_ptr(),
                i_ptr,
                i_len,
                expected_width,
                expected_rows,
                expected_components,
                decode_mode,
                i32::from(allow_no_eoi),
                i32::from(allow_overtall),
                max_mem_bytes,
                out.as_mut_ptr(),
                out.len(),
                &mut written,
                &mut hdr,
                err_buf.as_mut_ptr(),
                ERR_BUF_LEN,
            )
        };
        if rc != 0 {
            return Err(c_codec_err(scheme, &err_buf, "JPEG decode failed"));
        }
        Ok((written, hdr))
    }
}

struct JpegEncCtxGuard {
    ptr: NonNull<LibtiffRsJpegEncCtx>,
}

// SAFETY: Each `LibtiffRsJpegEncCtx` owns an isolated libjpeg compress struct and output buffer;
// access requires exclusive `&mut JpegEncCtxGuard`.
unsafe impl Send for JpegEncCtxGuard {}

impl Drop for JpegEncCtxGuard {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was returned by `libtiff_rs_jpeg_enc_ctx_new` and not yet freed.
        unsafe { libtiff_rs_jpeg_enc_ctx_free(self.ptr.as_ptr()) };
    }
}

impl JpegEncCtxGuard {
    fn new(scheme: u16) -> TiffResult<Self> {
        let mut err_buf = [0 as c_char; ERR_BUF_LEN];
        // SAFETY: `err_buf` points to valid stack memory of `ERR_BUF_LEN` bytes.
        let raw = unsafe { libtiff_rs_jpeg_enc_ctx_new(err_buf.as_mut_ptr(), ERR_BUF_LEN) };
        let ptr = NonNull::new(raw)
            .ok_or_else(|| c_codec_err(scheme, &err_buf, "failed to allocate JPEG encode context"))?;
        Ok(Self { ptr })
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_tables(
        &mut self,
        quality: i32,
        tables_mode: i32,
        enc_mode: i32,
        components: i32,
        h_samp: i32,
        v_samp: i32,
        max_mem_bytes: i64,
        scheme: u16,
    ) -> TiffResult<Vec<u8>> {
        let mut out_ptr: *const u8 = ptr::null();
        let mut out_len = 0_usize;
        let mut err_buf = [0 as c_char; ERR_BUF_LEN];
        // SAFETY: `self.ptr` is an initialized `LibtiffRsJpegEncCtx`; returned `out_ptr` remains
        // valid until the next call on `self.ptr`.
        let rc = unsafe {
            libtiff_rs_jpeg_enc_ctx_encode_tables(
                self.ptr.as_ptr(),
                quality,
                tables_mode,
                enc_mode,
                components,
                h_samp,
                v_samp,
                max_mem_bytes,
                &mut out_ptr,
                &mut out_len,
                err_buf.as_mut_ptr(),
                ERR_BUF_LEN,
            )
        };
        if rc != 0 {
            return Err(c_codec_err(scheme, &err_buf, "JPEG table generation failed"));
        }
        Ok(borrowed_c_slice(out_ptr, out_len, scheme)?.to_vec())
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_into(
        &mut self,
        input: &[u8],
        width: u32,
        rows: u32,
        components: i32,
        enc_mode: i32,
        quality: i32,
        suppress_tables_mode: i32,
        h_samp: i32,
        v_samp: i32,
        restart_interval: i32,
        separate_plane_id: i32,
        cap_hint: usize,
        max_mem_bytes: i64,
        out: &mut Vec<u8>,
        tracker: &mut AllocTracker,
        scheme: u16,
    ) -> TiffResult<()> {
        let mut out_ptr: *const u8 = ptr::null();
        let mut out_len = 0_usize;
        let mut err_buf = [0 as c_char; ERR_BUF_LEN];
        // SAFETY: `self.ptr` and `input` remain valid for the duration of the C call; returned
        // `out_ptr` points into `ctx->buf` until we copy it into `out`.
        let rc = unsafe {
            libtiff_rs_jpeg_enc_ctx_encode(
                self.ptr.as_ptr(),
                input.as_ptr(),
                input.len(),
                width,
                rows,
                components,
                enc_mode,
                quality,
                suppress_tables_mode,
                h_samp,
                v_samp,
                restart_interval,
                separate_plane_id,
                cap_hint,
                max_mem_bytes,
                &mut out_ptr,
                &mut out_len,
                err_buf.as_mut_ptr(),
                ERR_BUF_LEN,
            )
        };
        if rc != 0 {
            return Err(c_codec_err(scheme, &err_buf, "JPEG encode failed"));
        }
        let bytes = borrowed_c_slice(out_ptr, out_len, scheme)?;
        tracker.try_reserve_vec(out, bytes.len(), "JPEGEncode")?;
        out.extend_from_slice(bytes);
        Ok(())
    }
}

fn c_codec_err(scheme: u16, err_buf: &[c_char; ERR_BUF_LEN], fallback: &str) -> TiffError {
    TiffError::Codec {
        scheme,
        message: c_err_string(err_buf, fallback),
    }
}

pub(crate) fn c_err_string(err_buf: &[c_char; ERR_BUF_LEN], fallback: &str) -> String {
    // SAFETY: `jpeg_bridge.c` always NUL-terminates `err_buf` when `err_cap > 0`, and `err_buf`
    // is zero-initialized prior to every C call.
    let s = unsafe { CStr::from_ptr(err_buf.as_ptr()) }.to_string_lossy();
    if s.is_empty() {
        fallback.to_owned()
    } else {
        s.into_owned()
    }
}

pub(crate) fn bridge_abi_marker() -> i32 {
    // SAFETY: Pure C marker function taking no pointers and returning an int.
    unsafe { libtiff_rs_jpeg_bridge_abi_marker() }
}

pub(crate) fn effective_jpeg_max_mem(tracker: &AllocTracker) -> i64 {
    let single = (tracker.max_single() > 0).then_some(tracker.max_single());
    let cum_rem = (tracker.max_cumulated() > 0).then(|| {
        tracker
            .max_cumulated()
            .saturating_sub(tracker.current_cumulated())
            .max(1)
    });
    match (single, cum_rem) {
        (Some(s), Some(c)) => s.min(c).min(i64::MAX as usize) as i64,
        (Some(s), None) => s.min(i64::MAX as usize) as i64,
        (None, Some(c)) => c.min(i64::MAX as usize) as i64,
        (None, None) => 0,
    }
}

pub(crate) fn effective_jpeg_max_mem_with_override(
    tracker: &AllocTracker,
    cached_max_mem: i64,
) -> i64 {
    let live = effective_jpeg_max_mem(tracker);
    match (live > 0, cached_max_mem > 0) {
        (true, true) => live.min(cached_max_mem),
        (true, false) => live,
        (false, true) => cached_max_mem,
        (false, false) => 0,
    }
}

pub(crate) fn slice_ptr_len(opt: Option<&[u8]>) -> (*const u8, usize) {
    match opt {
        Some(s) if !s.is_empty() => (s.as_ptr(), s.len()),
        _ => (ptr::null(), 0),
    }
}

pub(crate) fn jpeg_bridge_peek_header(
    scheme: u16,
    tables: Option<&[u8]>,
    input: Option<&[u8]>,
    max_mem_bytes: i64,
) -> TiffResult<LibtiffRsJpegHeader> {
    let (t_ptr, t_len) = slice_ptr_len(tables);
    let (i_ptr, i_len) = slice_ptr_len(input);
    let mut hdr = LibtiffRsJpegHeader::default();
    let mut err_buf = [0 as c_char; ERR_BUF_LEN];
    // SAFETY: All pointers reference valid stack/slice buffers for the duration of the C call;
    // any libjpeg `longjmp` is strictly contained within `libtiff_rs_jpeg_peek_header`.
    let rc = unsafe {
        libtiff_rs_jpeg_peek_header(
            t_ptr,
            t_len,
            i_ptr,
            i_len,
            max_mem_bytes,
            &mut hdr,
            err_buf.as_mut_ptr(),
            ERR_BUF_LEN,
        )
    };
    if rc != 0 {
        return Err(TiffError::Codec {
            scheme,
            message: c_err_string(&err_buf, "JPEG header peek failed"),
        });
    }
    Ok(hdr)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn jpeg_bridge_decode(
    scheme: u16,
    tables: Option<&[u8]>,
    input: &[u8],
    expected_width: u32,
    expected_rows: u32,
    expected_components: i32,
    decode_mode: i32,
    allow_no_eoi: bool,
    max_mem_bytes: i64,
    out: &mut [u8],
) -> TiffResult<usize> {
    let (t_ptr, t_len) = slice_ptr_len(tables);
    let (i_ptr, i_len) = slice_ptr_len(Some(input));
    let mut written = 0_usize;
    let mut err_buf = [0 as c_char; ERR_BUF_LEN];
    // SAFETY: `tables`, `input`, and `out` point to valid Rust slices for the duration of the call;
    // `setjmp`/`longjmp` is strictly contained inside `libtiff_rs_jpeg_decode`.
    let rc = unsafe {
        libtiff_rs_jpeg_decode(
            t_ptr,
            t_len,
            i_ptr,
            i_len,
            expected_width,
            expected_rows,
            expected_components,
            decode_mode,
            i32::from(allow_no_eoi),
            max_mem_bytes,
            out.as_mut_ptr(),
            out.len(),
            &mut written,
            err_buf.as_mut_ptr(),
            ERR_BUF_LEN,
        )
    };
    if rc != 0 {
        return Err(TiffError::Codec {
            scheme,
            message: c_err_string(&err_buf, "JPEG decode failed"),
        });
    }
    Ok(written)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn jpeg_bridge_encode_tables(
    scheme: u16,
    quality: i32,
    tables_mode: i32,
    enc_mode: i32,
    components: i32,
    h_samp: i32,
    v_samp: i32,
    max_mem_bytes: i64,
) -> TiffResult<OwnedJpegBuf> {
    let mut out_ptr = ptr::null_mut();
    let mut out_len = 0_usize;
    let mut err_buf = [0 as c_char; ERR_BUF_LEN];
    // SAFETY: `out_ptr`, `out_len`, and `err_buf` point to valid stack slots; any C heap buffer
    // returned on success is wrapped in `OwnedJpegBuf` for RAII `free`.
    let rc = unsafe {
        libtiff_rs_jpeg_encode_tables(
            quality,
            tables_mode,
            enc_mode,
            components,
            h_samp,
            v_samp,
            max_mem_bytes,
            &mut out_ptr,
            &mut out_len,
            err_buf.as_mut_ptr(),
            ERR_BUF_LEN,
        )
    };
    if rc != 0 {
        return Err(TiffError::Codec {
            scheme,
            message: c_err_string(&err_buf, "JPEG table generation failed"),
        });
    }
    Ok(OwnedJpegBuf {
        ptr: out_ptr,
        len: out_len,
    })
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn jpeg_bridge_encode_image(
    scheme: u16,
    input: &[u8],
    width: u32,
    rows: u32,
    components: i32,
    enc_mode: i32,
    quality: i32,
    suppress_tables_mode: i32,
    h_samp: i32,
    v_samp: i32,
    restart_interval: i32,
    separate_plane_id: i32,
    max_mem_bytes: i64,
) -> TiffResult<OwnedJpegBuf> {
    let mut out_ptr = ptr::null_mut();
    let mut out_len = 0_usize;
    let mut err_buf = [0 as c_char; ERR_BUF_LEN];
    // SAFETY: `input` is a valid readable slice and `out_ptr`/`out_len`/`err_buf` are valid stack
    // pointers; any returned buffer is freed by `OwnedJpegBuf::drop`.
    let rc = unsafe {
        libtiff_rs_jpeg_encode_image(
            input.as_ptr(),
            input.len(),
            width,
            rows,
            components,
            enc_mode,
            quality,
            suppress_tables_mode,
            h_samp,
            v_samp,
            restart_interval,
            separate_plane_id,
            max_mem_bytes,
            &mut out_ptr,
            &mut out_len,
            err_buf.as_mut_ptr(),
            ERR_BUF_LEN,
        )
    };
    if rc != 0 {
        return Err(TiffError::Codec {
            scheme,
            message: c_err_string(&err_buf, "JPEG encode failed"),
        });
    }
    Ok(OwnedJpegBuf {
        ptr: out_ptr,
        len: out_len,
    })
}

fn borrowed_c_slice<'a>(ptr: *const u8, len: usize, scheme: u16) -> TiffResult<&'a [u8]> {
    if ptr.is_null() || len == 0 {
        return Err(TiffError::Codec {
            scheme,
            message: "JPEG encoder produced empty output".to_owned(),
        });
    }
    // SAFETY: `ptr` points to `len` initialized bytes returned by `c_shim/jpeg_bridge.c` and
    // remains valid until the next call on the owning encoder context.
    Ok(unsafe { std::slice::from_raw_parts(ptr, len) })
}

pub(crate) fn validate_ycbcr_subsampling(scheme: u16, sub: [u16; 2]) -> TiffResult<(u16, u16)> {
    if !matches!(sub[0], 1 | 2 | 4) || !matches!(sub[1], 1 | 2 | 4) {
        return Err(TiffError::Codec {
            scheme,
            message: format!(
                "invalid YCbCrSubsampling [{}, {}] (expected 1, 2, or 4)",
                sub[0], sub[1]
            ),
        });
    }
    Ok((sub[0], sub[1]))
}

pub(crate) fn checked_plane_bytes(
    scheme: u16,
    width: u32,
    rows: u32,
    components: usize,
) -> TiffResult<usize> {
    let module = if scheme == COMPRESSION_JPEG { "JPEG" } else { "OJPEG" };
    (width as usize)
        .checked_mul(rows as usize)
        .and_then(|px| px.checked_mul(components))
        .ok_or_else(|| TiffError::integer_overflow(module))
}

pub(crate) fn ycbcr_packed_layout(
    scheme: u16,
    width: u32,
    rows: u32,
    sub: [u16; 2],
) -> TiffResult<(u64, usize)> {
    if width == 0 || rows == 0 {
        return Err(TiffError::Codec {
            scheme,
            message: "JPEG width and rows must be non-zero".to_owned(),
        });
    }
    let (h, v) = validate_ycbcr_subsampling(scheme, sub)?;
    let x_blocks = u64::from(width).div_ceil(u64::from(h));
    let y_blocks = u64::from(rows).div_ceil(u64::from(v));
    let clump_bytes = u64::from(h) * u64::from(v) + 2;
    let yblock_bytes = x_blocks
        .checked_mul(clump_bytes)
        .ok_or_else(|| TiffError::integer_overflow("JPEG"))?;
    let total_u64 = yblock_bytes
        .checked_mul(y_blocks)
        .ok_or_else(|| TiffError::integer_overflow("JPEG"))?;
    let total = usize::try_from(total_u64)
        .map_err(|_| TiffError::integer_overflow("JPEG"))?;
    // Match `ImageGeometry::scanline_size64_upsampled` / `tif_strip.c` (`samplingrow_size / v`).
    let row_bytes = yblock_bytes / u64::from(v);
    Ok((row_bytes, total))
}

pub(crate) fn parse_i32_field(tag: u32, val: &CodecFieldVal) -> TiffResult<i32> {
    match *val {
        CodecFieldVal::I32(v) => Ok(v),
        CodecFieldVal::U16(v) => Ok(i32::from(v)),
        CodecFieldVal::U32(v) => i32::try_from(v).map_err(|_| TiffError::InvalidTagValue {
            tag,
            message: format!("tag {tag} value {v} out of i32 range"),
        }),
        _ => Err(TiffError::InvalidTagValue {
            tag,
            message: format!("tag {tag} requires an integer value"),
        }),
    }
}

fn jpeg_err(msg: impl Into<String>) -> TiffError {
    TiffError::Codec {
        scheme: COMPRESSION_JPEG,
        message: msg.into(),
    }
}

fn round_up_mcu(val: u32, unit: u32) -> u32 {
    let v = val.max(1);
    let rem = v % unit;
    if rem == 0 {
        v
    } else {
        v.checked_add(unit - rem)
            .unwrap_or((u32::MAX / unit) * unit)
    }
}

fn has_nonzero_tables(tables: Option<&[u8]>) -> bool {
    tables.is_some_and(|t| t.iter().any(|&b| b != 0))
}

/// [`CompressionCodec`] implementation for TIFF Technical Note #2 JPEG (`COMPRESSION_JPEG = 7`).
pub struct JpegCodec {
    quality: i32,
    color_mode: i32,
    tables_mode: i32,
    ycbcr_subsampling: [u16; 2],
    photometric: u16,
    samples_per_pixel: u16,
    planar_config: u16,
    bits_per_sample: u16,
    image_length: u32,
    rows_per_strip: u32,
    current_sample: u16,
    jpeg_tables: Option<Vec<u8>>,
    jpeg_tables_explicit: bool,
    encode_tables_dirty: bool,
    max_mem_bytes: i64,
    max_ratio: u64,
    dec_ctx: Option<JpegDecCtxGuard>,
    dec_tables_synced: bool,
    enc_ctx: Option<JpegEncCtxGuard>,
    last_decode_warn_flags: u32,
}

impl fmt::Debug for JpegCodec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JpegCodec")
            .field("quality", &self.quality)
            .field("color_mode", &self.color_mode)
            .field("tables_mode", &self.tables_mode)
            .field("ycbcr_subsampling", &self.ycbcr_subsampling)
            .field("photometric", &self.photometric)
            .field("samples_per_pixel", &self.samples_per_pixel)
            .field("planar_config", &self.planar_config)
            .field("has_dec_ctx", &self.dec_ctx.is_some())
            .field("has_enc_ctx", &self.enc_ctx.is_some())
            .finish()
    }
}

impl Clone for JpegCodec {
    fn clone(&self) -> Self {
        Self {
            quality: self.quality,
            color_mode: self.color_mode,
            tables_mode: self.tables_mode,
            ycbcr_subsampling: self.ycbcr_subsampling,
            photometric: self.photometric,
            samples_per_pixel: self.samples_per_pixel,
            planar_config: self.planar_config,
            bits_per_sample: self.bits_per_sample,
            image_length: self.image_length,
            rows_per_strip: self.rows_per_strip,
            current_sample: self.current_sample,
            jpeg_tables: self.jpeg_tables.clone(),
            jpeg_tables_explicit: self.jpeg_tables_explicit,
            encode_tables_dirty: self.encode_tables_dirty,
            max_mem_bytes: self.max_mem_bytes,
            max_ratio: self.max_ratio,
            dec_ctx: None,
            dec_tables_synced: false,
            enc_ctx: None,
            last_decode_warn_flags: 0,
        }
    }
}

impl Default for JpegCodec {
    fn default() -> Self {
        Self::new()
    }
}

impl JpegCodec {
    /// Creates a [`JpegCodec`] with default TechNote #2 settings (`quality = 75`,
    /// `JPEGCOLORMODE_RAW`, `JPEGTABLESMODE_QUANT | JPEGTABLESMODE_HUFF`).
    pub fn new() -> Self {
        Self {
            quality: 75,
            color_mode: JPEGCOLORMODE_RAW,
            tables_mode: JPEGTABLESMODE_QUANT | JPEGTABLESMODE_HUFF,
            ycbcr_subsampling: [2, 2],
            photometric: PHOTOMETRIC_MINISBLACK,
            samples_per_pixel: 1,
            planar_config: PLANARCONFIG_CONTIG,
            bits_per_sample: 8,
            image_length: 0,
            rows_per_strip: u32::MAX,
            current_sample: 0,
            jpeg_tables: None,
            jpeg_tables_explicit: false,
            encode_tables_dirty: false,
            max_mem_bytes: 0,
            max_ratio: 0,
            dec_ctx: None,
            dec_tables_synced: false,
            enc_ctx: None,
            last_decode_warn_flags: 0,
        }
    }

    /// Returns the configured JPEG compression quality (`1..=100`).
    pub const fn quality(&self) -> i32 {
        self.quality
    }

    /// Returns the configured `TIFFTAG_JPEGCOLORMODE` (`JPEGCOLORMODE_RAW` or `JPEGCOLORMODE_RGB`).
    pub const fn color_mode(&self) -> i32 {
        self.color_mode
    }

    /// Returns the configured `TIFFTAG_JPEGTABLESMODE` bitmask (`0..=3`).
    pub const fn tables_mode(&self) -> i32 {
        self.tables_mode
    }

    /// Returns the active YCbCr subsampling factors (`[h_samp, v_samp]`).
    pub const fn ycbcr_subsampling(&self) -> [u16; 2] {
        self.ycbcr_subsampling
    }

    #[cfg(test)]
    pub(crate) const fn last_decode_warn_flags(&self) -> u32 {
        self.last_decode_warn_flags
    }

    fn mcu_extents(&self) -> (u32, u32) {
        let h = u32::from(self.ycbcr_subsampling[0].max(1));
        let v = u32::from(self.ycbcr_subsampling[1].max(1));
        (8 * h, 8 * v)
    }

    fn sync_from_dir(&mut self, dir: &CodecDirSnapshot) {
        self.photometric = dir.photometric;
        self.samples_per_pixel = dir.samples_per_pixel;
        self.planar_config = dir.planar_config;
        self.bits_per_sample = dir.bits_per_sample;
        self.image_length = dir.length;
        self.rows_per_strip = dir.rows_per_strip;
        self.ycbcr_subsampling = dir.ycbcr_subsampling;
        if dir.jpeg_tables.is_some()
            && !self.jpeg_tables_explicit
            && !self.encode_tables_dirty
            && self.jpeg_tables.as_deref() != dir.jpeg_tables.as_deref()
        {
            self.jpeg_tables = dir.jpeg_tables.clone();
            self.dec_ctx = None;
            self.dec_tables_synced = false;
        }
    }

    fn invalidate_tables(&mut self) {
        self.jpeg_tables = None;
        self.dec_ctx = None;
        self.dec_tables_synced = false;
        self.encode_tables_dirty = true;
    }

    fn encode_params_for_dir(
        photometric: u16,
        spp: u16,
        planar: u16,
        color_mode: i32,
        sub: [u16; 2],
    ) -> TiffResult<(i32, i32, i32, i32)> {
        if spp == 0 {
            return Err(jpeg_err("SamplesPerPixel must be non-zero"));
        }
        if planar == PLANARCONFIG_SEPARATE {
            if photometric == PHOTOMETRIC_YCBCR {
                let (h, v) = validate_ycbcr_subsampling(COMPRESSION_JPEG, sub)?;
                return Ok((JPEG_ENC_MODE_YCBCR_FROM_RGB, 3, i32::from(h), i32::from(v)));
            }
            return Ok((JPEG_ENC_MODE_GRAY, 1, 1, 1));
        }
        match spp {
            1 => Ok((JPEG_ENC_MODE_GRAY, 1, 1, 1)),
            3 => match photometric {
                PHOTOMETRIC_YCBCR => {
                    let (h, v) = validate_ycbcr_subsampling(COMPRESSION_JPEG, sub)?;
                    let mode = if color_mode == JPEGCOLORMODE_RGB {
                        JPEG_ENC_MODE_YCBCR_FROM_RGB
                    } else {
                        JPEG_ENC_MODE_RAW_YCBCR
                    };
                    Ok((mode, 3, i32::from(h), i32::from(v)))
                }
                PHOTOMETRIC_RGB => Ok((JPEG_ENC_MODE_RGB, 3, 1, 1)),
                _ => Ok((JPEG_ENC_MODE_UNKNOWN, 3, 1, 1)),
            },
            4 => {
                if photometric == PHOTOMETRIC_SEPARATED {
                    Ok((JPEG_ENC_MODE_CMYK, 4, 1, 1))
                } else {
                    Ok((JPEG_ENC_MODE_UNKNOWN, 4, 1, 1))
                }
            }
            n => Ok((JPEG_ENC_MODE_UNKNOWN, i32::from(n), 1, 1)),
        }
    }

    fn ensure_enc_ctx(&mut self) -> TiffResult<&mut JpegEncCtxGuard> {
        if self.enc_ctx.is_none() {
            self.enc_ctx = Some(JpegEncCtxGuard::new(COMPRESSION_JPEG)?);
        }
        Ok(self.enc_ctx.as_mut().expect("enc_ctx initialized"))
    }

    fn ensure_dec_ctx_tables(&mut self, max_mem: i64) -> TiffResult<&mut JpegDecCtxGuard> {
        if self.dec_ctx.is_none() {
            self.dec_tables_synced = false;
            self.dec_ctx = Some(JpegDecCtxGuard::new(COMPRESSION_JPEG)?);
        }
        let ctx = self.dec_ctx.as_mut().expect("dec_ctx initialized");
        if !self.dec_tables_synced {
            ctx.load_tables(self.jpeg_tables.as_deref(), max_mem, COMPRESSION_JPEG)?;
            self.dec_tables_synced = true;
        }
        Ok(ctx)
    }

    fn ensure_encode_tables_with_budget(
        &mut self,
        dir: &CodecDirSnapshot,
        max_mem: i64,
    ) -> TiffResult<()> {
        if self.jpeg_tables_explicit {
            return Ok(());
        }
        if !self.encode_tables_dirty && has_nonzero_tables(dir.jpeg_tables.as_deref()) {
            return Ok(());
        }
        if self.tables_mode == 0 {
            self.jpeg_tables = None;
            self.dec_ctx = None;
            self.dec_tables_synced = false;
            return Ok(());
        }
        let (enc_mode, comp, h, v) = Self::encode_params_for_dir(
            dir.photometric,
            dir.samples_per_pixel,
            dir.planar_config,
            self.color_mode,
            dir.ycbcr_subsampling,
        )?;
        let quality = self.quality;
        let tables_mode = self.tables_mode;
        let tables = self.ensure_enc_ctx()?.encode_tables(
            quality,
            tables_mode,
            enc_mode,
            comp,
            h,
            v,
            max_mem,
            COMPRESSION_JPEG,
        )?;
        self.jpeg_tables = Some(tables);
        self.dec_ctx = None;
        self.dec_tables_synced = false;
        Ok(())
    }

    fn validate_encode_dir(&self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        if dir.bits_per_sample != 8 {
            return Err(TiffError::Unsupported(format!(
                "JPEG only supports 8-bit samples, got BitsPerSample={}",
                dir.bits_per_sample
            )));
        }
        if dir.samples_per_pixel == 0 {
            return Err(jpeg_err("SamplesPerPixel must be non-zero"));
        }
        if dir.photometric == PHOTOMETRIC_YCBCR {
            if dir.samples_per_pixel != 3 {
                return Err(jpeg_err(format!(
                    "YCbCr JPEG requires SamplesPerPixel=3, got {}",
                    dir.samples_per_pixel
                )));
            }
            let (h, v) = validate_ycbcr_subsampling(COMPRESSION_JPEG, dir.ycbcr_subsampling)?;
            if usize::from(h) * usize::from(v) + 2 > 10 {
                return Err(jpeg_err(format!(
                    "YCbCrSubsampling [{h}, {v}] exceeds JPEG maximum 10 blocks per MCU"
                )));
            }
        }

        let (mcu_w, mcu_h) = if dir.photometric == PHOTOMETRIC_YCBCR {
            (
                8 * u32::from(dir.ycbcr_subsampling[0]),
                8 * u32::from(dir.ycbcr_subsampling[1]),
            )
        } else {
            (8, 8)
        };
        #[allow(clippy::manual_is_multiple_of)]
        if dir.is_tiled {
            if dir.tile_width == 0
                || dir.tile_length == 0
                || dir.tile_width % mcu_w != 0
                || dir.tile_length % mcu_h != 0
            {
                return Err(jpeg_err(format!(
                    "JPEG tile dimensions ({}x{}) must be non-zero multiples of MCU ({}x{})",
                    dir.tile_width, dir.tile_length, mcu_w, mcu_h
                )));
            }
        } else if dir.rows_per_strip != u32::MAX
            && dir.rows_per_strip < dir.length
            && (dir.rows_per_strip == 0 || dir.rows_per_strip % mcu_h != 0)
        {
            return Err(jpeg_err(format!(
                "JPEG RowsPerStrip ({}) must be a multiple of {}",
                dir.rows_per_strip, mcu_h
            )));
        }
        Ok(())
    }

    fn is_last_strip(&self, chunk: &ChunkInfo) -> bool {
        if chunk.is_tiled || self.image_length == 0 {
            return false;
        }
        let rps = if self.rows_per_strip == 0 || self.rows_per_strip == u32::MAX {
            self.image_length
        } else {
            self.rows_per_strip
        };
        let per_plane = self.image_length.div_ceil(rps);
        (chunk.index % u64::from(per_plane)) == u64::from(per_plane - 1)
    }

    /// Returns directory fields (`TIFFTAG_REFERENCEBLACKWHITE` for `YCbCr`, plus updated
    /// `TIFFTAG_JPEGTABLES` when needed) to persist before pre-write codec fixup runs.
    pub(crate) fn pre_write_dir_fields(&self, dir: &CodecDirSnapshot) -> Vec<(u32, TagValue)> {
        let mut fields = Vec::new();
        if dir.photometric == PHOTOMETRIC_YCBCR {
            fields.push((
                TIFFTAG_REFERENCEBLACKWHITE,
                TagValue::Rational(vec![
                    (0, 1),
                    (255, 1),
                    (128, 1),
                    (255, 1),
                    (128, 1),
                    (255, 1),
                ]),
            ));
        }
        if let Some(tables) = &self.jpeg_tables {
            let needs_tables =
                self.encode_tables_dirty || !has_nonzero_tables(dir.jpeg_tables.as_deref());
            if needs_tables
                && !tables.is_empty()
                && dir.jpeg_tables.as_deref() != Some(tables.as_slice())
            {
                fields.push((TIFFTAG_JPEGTABLES, TagValue::Undefined(tables.clone())));
            }
        }
        fields
    }

    /// Returns the upper compression-ratio bound matching LibTIFF `TIFFGetMaxCompressionRatio`.
    pub(crate) fn max_compression_ratio(&self, dir: &CodecDirSnapshot) -> u64 {
        if dir.photometric == PHOTOMETRIC_YCBCR
            && dir.planar_config == PLANARCONFIG_CONTIG
            && dir.samples_per_pixel == 3
        {
            match dir.ycbcr_subsampling {
                [2, 2] => {
                    if dir.bits_per_sample == 12 {
                        768
                    } else {
                        512
                    }
                }
                _ => 0,
            }
        } else if dir.bits_per_sample == 12 {
            384
        } else {
            256
        }
    }
}

impl CompressionCodec for JpegCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_JPEG
    }

    fn name(&self) -> &str {
        "JPEG"
    }

    fn handles_fill_order(&self) -> bool {
        true
    }

    fn set_max_ratio(&mut self, max_ratio: u64) {
        self.max_ratio = max_ratio;
    }

    fn is_upsampled(&self) -> bool {
        self.color_mode == JPEGCOLORMODE_RGB
            && self.photometric == PHOTOMETRIC_YCBCR
            && self.planar_config == PLANARCONFIG_CONTIG
    }

    fn user_layout(
        &self,
        dir: &CodecDirSnapshot,
        width: u32,
        rows: u32,
        _is_encode: bool,
    ) -> TiffResult<Option<UserChunkLayout>> {
        if dir.photometric == PHOTOMETRIC_YCBCR
            && dir.planar_config == PLANARCONFIG_CONTIG
            && dir.samples_per_pixel == 3
            && !self.is_upsampled()
        {
            let (row_bytes, expected_decoded_bytes) =
                ycbcr_packed_layout(COMPRESSION_JPEG, width, rows, dir.ycbcr_subsampling)?;
            return Ok(Some(UserChunkLayout {
                row_bytes,
                expected_decoded_bytes,
                bits_per_sample: dir.bits_per_sample,
                sample_format: dir.sample_format,
            }));
        }
        Ok(None)
    }

    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        codec_fields_for_scheme(COMPRESSION_JPEG)
    }

    fn pre_write_dir_fields(&self, dir: &CodecDirSnapshot) -> Vec<(u32, TagValue)> {
        JpegCodec::pre_write_dir_fields(self, dir)
    }

    fn max_compression_ratio(&self, dir: &CodecDirSnapshot) -> u64 {
        JpegCodec::max_compression_ratio(self, dir)
    }

    fn default_strip_size(&self, s: u32) -> u32 {
        if self.image_length > 0 && s >= self.image_length {
            s
        } else {
            let (_, mcu_h) = self.mcu_extents();
            round_up_mcu(s, mcu_h)
        }
    }

    fn default_tile_size(&self, w: u32, l: u32) -> (u32, u32) {
        let (mcu_w, mcu_h) = self.mcu_extents();
        let rw = if (w as i32) < 1 {
            256
        } else {
            round_up_mcu(w, mcu_w)
        };
        let rl = if (l as i32) < 1 {
            256
        } else {
            round_up_mcu(l, mcu_h)
        };
        (rw, rl)
    }

    fn fixup_tags(
        &mut self,
        dir: &mut CodecDirSnapshot,
        io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        let max_mem = effective_jpeg_max_mem(io.tracker());
        self.max_mem_bytes = max_mem;
        self.sync_from_dir(dir);

        if !dir.read_mode {
            self.validate_encode_dir(dir)?;
            self.ensure_encode_tables_with_budget(dir, max_mem)?;
            if !self.jpeg_tables_explicit
                && !self.encode_tables_dirty
                && has_nonzero_tables(dir.jpeg_tables.as_deref())
            {
                return Ok(());
            }
            if let Some(tables) = &self.jpeg_tables {
                if dir.jpeg_tables.as_deref() != Some(tables.as_slice()) {
                    io.tracker().check_limit(tables.len(), "JPEGTables")?;
                    dir.jpeg_tables = Some(tables.clone());
                }
            } else {
                dir.jpeg_tables = None;
            }
            return Ok(());
        }

        // Read-mode JPEGFixupTagsSubsampling only inspects YCbCr CONTIG 3-component strip/tile 0.
        if !(dir.photometric == PHOTOMETRIC_YCBCR
            && dir.planar_config == PLANARCONFIG_CONTIG
            && dir.samples_per_pixel == 3)
        {
            return Ok(());
        }

        let mut tracked_len = 0_usize;
        let mut strip0: Option<Vec<u8>> = None;
        if io.strile_count() > 0 {
            match (io.strile_offset(0), io.strile_byte_count(0)) {
                (Ok(off), Ok(cnt)) if off > 0 && cnt > 0 => {
                    let len = usize::try_from(cnt.min(MAX_FIXUP_PROBE_BYTES as u64))
                        .unwrap_or(MAX_FIXUP_PROBE_BYTES);
                    let mut buf = Vec::new();
                    tracked_len = io.tracker().try_reserve_vec(&mut buf, len, "JPEG")?;
                    buf.resize(len, 0);
                    match io.read_raw_at(off, &mut buf) {
                        Ok(n) => {
                            buf.truncate(n);
                            strip0 = Some(buf);
                        }
                        Err(e) => {
                            drop(buf);
                            io.tracker().record_free(tracked_len);
                            return Err(e);
                        }
                    }
                }
                (Err(TiffError::Unsupported(_)), _) | (_, Err(TiffError::Unsupported(_))) => {}
                (Err(e), _) => return Err(e),
                (_, Err(e)) => return Err(e),
                _ => {}
            }
        }

        let tables_ref = dir.jpeg_tables.as_deref();
        let peek_res = if tables_ref.is_some() || strip0.is_some() {
            Some(jpeg_bridge_peek_header(
                COMPRESSION_JPEG,
                tables_ref,
                strip0.as_deref(),
                max_mem,
            ))
        } else {
            None
        };
        drop(strip0);
        io.tracker().record_free(tracked_len);

        if let Some(res) = peek_res {
            match res {
                Ok(hdr) => {
                    if hdr.saw_sof != 0
                        && hdr.num_components == 3
                        && hdr.h_samp[1] == 1
                        && hdr.v_samp[1] == 1
                        && hdr.h_samp[2] == 1
                        && hdr.v_samp[2] == 1
                    {
                        let sub = [u16::from(hdr.h_samp[0]), u16::from(hdr.v_samp[0])];
                        if matches!(sub[0], 1 | 2 | 4)
                            && matches!(sub[1], 1 | 2 | 4)
                            && sub != dir.ycbcr_subsampling
                        {
                            io.emit_diagnostic(&Diagnostic::warning(
                                "JPEGFixupTagsSubsampling",
                                "Subsampling tag is not set or wrong, using JPEG sampling (%u, %u)",
                                vec![
                                    DiagArg::U32(u32::from(sub[0])),
                                    DiagArg::U32(u32::from(sub[1])),
                                ],
                            ));
                            dir.ycbcr_subsampling = sub;
                            self.ycbcr_subsampling = sub;
                        }
                    }
                }
                Err(_) => {
                    io.emit_diagnostic(&Diagnostic::warning(
                        "JPEGFixupTagsSubsampling",
                        "Unable to auto-correct subsampling values",
                        vec![],
                    ));
                }
            }
        }
        Ok(())
    }

    fn setup_decode(
        &mut self,
        dir: &CodecDirSnapshot,
        io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        if dir.bits_per_sample != 8 {
            return Err(TiffError::Unsupported(format!(
                "JPEG only supports 8-bit samples, got BitsPerSample={}",
                dir.bits_per_sample
            )));
        }
        if dir.samples_per_pixel == 0 {
            return Err(TiffError::Unsupported(format!(
                "JPEG unsupported SamplesPerPixel={}",
                dir.samples_per_pixel
            )));
        }
        if dir.photometric == PHOTOMETRIC_YCBCR && dir.planar_config == PLANARCONFIG_CONTIG {
            if dir.samples_per_pixel != 3 {
                return Err(jpeg_err(format!(
                    "YCbCr JPEG requires SamplesPerPixel=3, got {}",
                    dir.samples_per_pixel
                )));
            }
            validate_ycbcr_subsampling(COMPRESSION_JPEG, dir.ycbcr_subsampling)?;
        }
        if dir.jpeg_tables.is_none() && !self.jpeg_tables_explicit && self.jpeg_tables.is_some() {
            self.jpeg_tables = None;
            self.dec_ctx = None;
            self.dec_tables_synced = false;
        }
        self.max_mem_bytes = effective_jpeg_max_mem(io.tracker());
        self.sync_from_dir(dir);
        Ok(())
    }

    fn setup_encode(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.validate_encode_dir(dir)?;
        self.sync_from_dir(dir);
        self.ensure_encode_tables_with_budget(dir, self.max_mem_bytes)
    }

    fn pre_decode(&mut self, sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.current_sample = sample;
        self.sync_from_dir(dir);
        Ok(())
    }

    fn pre_encode(&mut self, sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.current_sample = sample;
        self.sync_from_dir(dir);
        Ok(())
    }

    fn vset_field(&mut self, tag: u32, val: CodecFieldVal) -> TiffResult<bool> {
        match tag {
            TIFFTAG_JPEGQUALITY => {
                let q = parse_i32_field(tag, &val)?;
                if !(1..=100).contains(&q) {
                    return Err(jpeg_err(format!(
                        "invalid JPEG quality {q} (expected 1..=100)"
                    )));
                }
                if !self.jpeg_tables_explicit {
                    self.invalidate_tables();
                }
                self.quality = q;
                Ok(true)
            }
            TIFFTAG_JPEGCOLORMODE => {
                let m = parse_i32_field(tag, &val)?;
                if !matches!(m, JPEGCOLORMODE_RAW | JPEGCOLORMODE_RGB) {
                    return Err(jpeg_err(format!(
                        "invalid JPEG color mode {m} (expected 0=RAW or 1=RGB)"
                    )));
                }
                self.color_mode = m;
                Ok(true)
            }
            TIFFTAG_JPEGTABLESMODE => {
                let m = parse_i32_field(tag, &val)?;
                let allowed = JPEGTABLESMODE_QUANT | JPEGTABLESMODE_HUFF;
                if (m & !allowed) != 0 {
                    return Err(jpeg_err(format!(
                        "invalid JPEGTablesMode {m} (expected bitmask of QUANT|HUFF)"
                    )));
                }
                if !self.jpeg_tables_explicit {
                    self.invalidate_tables();
                }
                self.tables_mode = m;
                Ok(true)
            }
            TIFFTAG_JPEGTABLES => {
                let bytes = val
                    .as_bytes()
                    .ok_or_else(|| jpeg_err("JPEGTables requires byte payload"))?;
                if bytes.is_empty() {
                    return Err(jpeg_err("JPEGTables cannot be empty"));
                }
                self.jpeg_tables = Some(bytes.to_vec());
                self.jpeg_tables_explicit = true;
                self.encode_tables_dirty = false;
                self.dec_ctx = None;
                self.dec_tables_synced = false;
                Ok(true)
            }
            TIFFTAG_PHOTOMETRIC => {
                if let Some(p) = val.as_u16() {
                    if self.photometric != p && !self.jpeg_tables_explicit {
                        self.invalidate_tables();
                    }
                    self.photometric = p;
                }
                Ok(false)
            }
            TIFFTAG_SAMPLESPERPIXEL => {
                if let Some(s) = val.as_u16() {
                    self.samples_per_pixel = s;
                }
                Ok(false)
            }
            TIFFTAG_PLANARCONFIG => {
                if let Some(pc) = val.as_u16() {
                    self.planar_config = pc;
                }
                Ok(false)
            }
            TIFFTAG_BITSPERSAMPLE => {
                if let Some(b) = val.as_u16() {
                    self.bits_per_sample = b;
                }
                Ok(false)
            }
            TIFFTAG_YCBCRSUBSAMPLING => {
                if let Some(sub) = val.as_u16_slice() {
                    if sub.len() >= 2 {
                        self.ycbcr_subsampling = [sub[0], sub[1]];
                    }
                }
                Ok(false)
            }
            TIFFTAG_IMAGELENGTH => {
                if let Some(len) = val.as_u32() {
                    self.image_length = len;
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        match tag {
            TIFFTAG_JPEGQUALITY => Some(CodecFieldVal::I32(self.quality)),
            TIFFTAG_JPEGCOLORMODE => Some(CodecFieldVal::I32(self.color_mode)),
            TIFFTAG_JPEGTABLESMODE => Some(CodecFieldVal::I32(self.tables_mode)),
            TIFFTAG_JPEGTABLES => self
                .jpeg_tables
                .as_ref()
                .map(|b| CodecFieldVal::Bytes(b.clone())),
            _ => None,
        }
    }

    fn print_dir(&self, out: &mut dyn fmt::Write, _flags: u32) -> fmt::Result {
        if let Some(tables) = &self.jpeg_tables {
            writeln!(out, "  JPEG Tables: ({} bytes)", tables.len())?;
        }
        Ok(())
    }

    fn cleanup(&mut self) {
        *self = Self::new();
    }

    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        if chunk.bits_per_sample != 8 {
            return Err(TiffError::Unsupported(format!(
                "JPEG only supports 8-bit samples, got BitsPerSample={}",
                chunk.bits_per_sample
            )));
        }
        if chunk.width == 0 || chunk.rows == 0 {
            return Err(jpeg_err("JPEG chunk width and rows must be non-zero"));
        }

        let is_separate = chunk.planar_config == PLANARCONFIG_SEPARATE;
        let expected_components = if is_separate {
            1_i32
        } else {
            i32::from(chunk.samples_per_pixel)
        };
        let is_raw_ycbcr = !is_separate
            && chunk.photometric == PHOTOMETRIC_YCBCR
            && chunk.samples_per_pixel == 3
            && self.color_mode != JPEGCOLORMODE_RGB;
        let (h_sub, v_sub) = if is_separate && chunk.photometric == PHOTOMETRIC_YCBCR {
            validate_ycbcr_subsampling(COMPRESSION_JPEG, self.ycbcr_subsampling)?
        } else {
            (1, 1)
        };
        let is_sep_chroma =
            is_separate && chunk.photometric == PHOTOMETRIC_YCBCR && self.current_sample > 0 && (h_sub > 1 || v_sub > 1);
        let dec_w = if is_sep_chroma {
            chunk.width.div_ceil(u32::from(h_sub))
        } else {
            chunk.width
        };
        let dec_h = if is_sep_chroma {
            chunk.rows.div_ceil(u32::from(v_sub))
        } else {
            chunk.rows
        };

        let mut hint_sub = [2_u16, 2];
        let (decode_mode, expected_bytes) = if is_raw_ycbcr {
            let sub = validate_ycbcr_subsampling(COMPRESSION_JPEG, self.ycbcr_subsampling)
                .map(|(h, v)| [h, v])
                .unwrap_or([2, 2]);
            hint_sub = sub;
            let (_, hint_total) = ycbcr_packed_layout(COMPRESSION_JPEG, chunk.width, chunk.rows, sub)?;
            (JPEG_DECODE_MODE_RAW_YCBCR, hint_total)
        } else if !is_separate
            && chunk.photometric == PHOTOMETRIC_YCBCR
            && chunk.samples_per_pixel == 3
            && self.color_mode == JPEGCOLORMODE_RGB
        {
            let total = checked_plane_bytes(COMPRESSION_JPEG, chunk.width, chunk.rows, 3)?;
            (JPEG_DECODE_MODE_RGB, total)
        } else {
            let total = checked_plane_bytes(
                COMPRESSION_JPEG,
                chunk.width,
                chunk.rows,
                expected_components as usize,
            )?;
            (JPEG_DECODE_MODE_NATIVE, total)
        };

        let bomb = CompressionBombGuard::new(self.max_ratio, 0);
        bomb.check_output(input.len(), expected_bytes as u64)?;
        check_out_capacity(COMPRESSION_JPEG, self.name(), out.len(), expected_bytes)?;
        tracker.check_limit(expected_bytes, "JPEGDecode")?;

        let allow_overtall = self.is_last_strip(chunk);
        let max_mem = effective_jpeg_max_mem_with_override(tracker, self.max_mem_bytes);
        let res = self.ensure_dec_ctx_tables(max_mem)?.decode(
            input,
            dec_w,
            dec_h,
            expected_components,
            decode_mode,
            false,
            allow_overtall,
            max_mem,
            out,
            COMPRESSION_JPEG,
        );
        let (written, hdr) = match res {
            Ok(pair) => pair,
            Err(e) => {
                self.dec_tables_synced = false;
                if self.jpeg_tables.is_none() {
                    self.dec_ctx = None;
                }
                return Err(e);
            }
        };
        self.last_decode_warn_flags = hdr.warn_flags;

        let final_expected = if is_raw_ycbcr {
            let actual_sub = [u16::from(hdr.h_samp[0]), u16::from(hdr.v_samp[0])];
            if actual_sub != hint_sub {
                let (_, actual_total) =
                    ycbcr_packed_layout(COMPRESSION_JPEG, chunk.width, chunk.rows, actual_sub)?;
                bomb.check_output(input.len(), actual_total as u64)?;
                check_out_capacity(COMPRESSION_JPEG, self.name(), out.len(), actual_total)?;
                tracker.check_limit(actual_total, "JPEGDecode")?;
                actual_total
            } else {
                expected_bytes
            }
        } else {
            expected_bytes
        };

        if is_sep_chroma {
            let sub_w = dec_w as usize;
            let sub_h = dec_h as usize;
            let full_w = chunk.width as usize;
            let rows_decoded = (written / sub_w).min(sub_h);
            out[rows_decoded * full_w..final_expected].fill(0);
            for r in (0..rows_decoded).rev() {
                let src_start = r * sub_w;
                let dst_start = r * full_w;
                if dst_start != src_start {
                    out.copy_within(src_start..src_start + sub_w, dst_start);
                }
                out[dst_start + sub_w..dst_start + full_w].fill(0);
            }
            return Ok(final_expected);
        }

        if written < final_expected {
            out[written..final_expected].fill(0);
            return Ok(final_expected);
        }
        Ok(written)
    }

    fn encode_chunk(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        if chunk.bits_per_sample != 8 {
            return Err(TiffError::Unsupported(format!(
                "JPEG only supports 8-bit samples, got BitsPerSample={}",
                chunk.bits_per_sample
            )));
        }
        if chunk.width == 0 || chunk.rows == 0 {
            return Err(jpeg_err("JPEG chunk width and rows must be non-zero"));
        }

        let is_separate = chunk.planar_config == PLANARCONFIG_SEPARATE;
        let max_mem = effective_jpeg_max_mem_with_override(tracker, self.max_mem_bytes);
        let mut suppress_mask = if self.jpeg_tables.is_some() {
            self.tables_mode
        } else {
            0
        };
        if (self.tables_mode & JPEGTABLESMODE_HUFF) == 0 {
            suppress_mask |= 4;
        }
        let quality = self.quality;

        let mut packed: Option<Vec<u8>> = None;
        let mut tracked_packed = 0_usize;
        let (enc_w, enc_h, comp, enc_mode, h, v, sep_id, cap_hint) = if is_separate {
            let needed = checked_plane_bytes(COMPRESSION_JPEG, chunk.width, chunk.rows, 1)?;
            if input.len() < needed {
                return Err(jpeg_err(format!(
                    "JPEG encode input {} smaller than expected {} bytes",
                    input.len(),
                    needed
                )));
            }
            let plane_id = i32::from(self.current_sample);
            if chunk.photometric == PHOTOMETRIC_YCBCR {
                let (h_sub, v_sub) =
                    validate_ycbcr_subsampling(COMPRESSION_JPEG, self.ycbcr_subsampling)?;
                if self.current_sample > 0 && (h_sub > 1 || v_sub > 1) {
                    let sub_w = chunk.width.div_ceil(u32::from(h_sub));
                    let sub_h = chunk.rows.div_ceil(u32::from(v_sub));
                    let packed_len = checked_plane_bytes(COMPRESSION_JPEG, sub_w, sub_h, 1)?;
                    let mut buf = Vec::new();
                    tracked_packed = tracker.try_reserve_vec(&mut buf, packed_len, "JPEGEncode")?;
                    let full_w = chunk.width as usize;
                    let sub_w_us = sub_w as usize;
                    for r in 0..(sub_h as usize) {
                        let start = r * full_w;
                        buf.extend_from_slice(&input[start..start + sub_w_us]);
                    }
                    packed = Some(buf);
                    (
                        sub_w,
                        sub_h,
                        1_i32,
                        JPEG_ENC_MODE_YCBCR_FROM_RGB,
                        1_i32,
                        1_i32,
                        plane_id,
                        packed_len,
                    )
                } else {
                    (
                        chunk.width,
                        chunk.rows,
                        1_i32,
                        JPEG_ENC_MODE_YCBCR_FROM_RGB,
                        1_i32,
                        1_i32,
                        plane_id,
                        needed,
                    )
                }
            } else {
                (
                    chunk.width,
                    chunk.rows,
                    1_i32,
                    JPEG_ENC_MODE_GRAY,
                    1_i32,
                    1_i32,
                    plane_id,
                    needed,
                )
            }
        } else {
            let (mode, c, hs, vs) = Self::encode_params_for_dir(
                chunk.photometric,
                chunk.samples_per_pixel,
                chunk.planar_config,
                self.color_mode,
                self.ycbcr_subsampling,
            )?;
            let needed_in = if mode == JPEG_ENC_MODE_RAW_YCBCR {
                ycbcr_packed_layout(COMPRESSION_JPEG, chunk.width, chunk.rows, self.ycbcr_subsampling)?
                    .1
            } else {
                checked_plane_bytes(COMPRESSION_JPEG, chunk.width, chunk.rows, c as usize)?
            };
            if input.len() < needed_in {
                return Err(jpeg_err(format!(
                    "JPEG encode input {} smaller than expected {} bytes",
                    input.len(),
                    needed_in
                )));
            }
            (chunk.width, chunk.rows, c, mode, hs, vs, -1_i32, needed_in)
        };

        let in_slice = packed.as_deref().unwrap_or(input);
        let res = self.ensure_enc_ctx()?.encode_into(
            in_slice,
            enc_w,
            enc_h,
            comp,
            enc_mode,
            quality,
            suppress_mask,
            h,
            v,
            0,
            sep_id,
            cap_hint,
            max_mem,
            out,
            tracker,
            COMPRESSION_JPEG,
        );
        if let Some(buf) = packed {
            drop(buf);
            tracker.record_free(tracked_packed);
        }
        res
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}
