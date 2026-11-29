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

//! ESRI LERC compression codec (`COMPRESSION_LERC = 34887`), backed by system `libLerc` 4.1.0,
//! `zlib`, and `libzstd`.

use std::borrow::Cow;
use std::ffi::{c_int, c_uint, c_void, CStr};
use std::fmt;
use std::ptr::{self, NonNull};

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::{
    COMPRESSION_LERC, EXTRASAMPLE_UNASSALPHA, LERC_ADD_COMPRESSION_DEFLATE,
    LERC_ADD_COMPRESSION_NONE, LERC_ADD_COMPRESSION_ZSTD, LERC_VERSION_2_4,
    PHOTOMETRIC_MINISBLACK, PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE, SAMPLEFORMAT_IEEEFP,
    SAMPLEFORMAT_INT, SAMPLEFORMAT_UINT, TIFFTAG_LERC_ADD_COMPRESSION, TIFFTAG_LERC_MAXZERROR,
    TIFFTAG_LERC_PARAMETERS, TIFFTAG_LERC_VERSION, TIFFTAG_ZIPQUALITY, TIFFTAG_ZSTD_LEVEL,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, CodecIoContext};
use tiff_io::field::{codec_fields_for_scheme, FieldDescriptor};
use tiff_io::tag_value::TagValue;

use crate::codec::{check_out_capacity, ChunkInfo, CompressionBombGuard, CompressionCodec};
use crate::zlib_raw::{
    DeflateEncoder, InflateDecoder, ZLIB_BEST_COMPRESSION, ZLIB_DEFAULT_COMPRESSION,
};
use crate::zstd_codec::ffi::{
    ZstdCCtx, ZstdDCtx, ZstdInBuffer, ZstdOutBuffer, ZSTD_CCtx_setParameter, ZSTD_compress2,
    ZSTD_compressBound, ZSTD_createCCtx, ZSTD_createDCtx, ZSTD_DCtx_reset,
    ZSTD_DCtx_setParameter, ZSTD_dParam_getBounds, ZSTD_decompressStream, ZSTD_freeCCtx,
    ZSTD_freeDCtx, ZSTD_getErrorCode, ZSTD_getErrorName, ZSTD_getFrameContentSize,
    ZSTD_isError, ZSTD_maxCLevel, ZSTD_CONTENTSIZE_ERROR, ZSTD_CONTENTSIZE_UNKNOWN,
    ZSTD_C_COMPRESSION_LEVEL, ZSTD_D_WINDOW_LOG_MAX,
    ZSTD_ERROR_FRAME_PARAMETER_WINDOW_TOO_LARGE, ZSTD_RESET_SESSION_ONLY,
};

#[cfg(test)]
#[path = "lerc_codec_tests.rs"]
mod lerc_codec_tests;

const LERC_MODULE: &str = "LERC";
const LERC_DEFAULT_ZSTD_LEVEL: i32 = 9;
const DEFAULT_WINDOW_LOG_MAX: u32 = 27;
const LERC_STATUS_BUFFER_TOO_SMALL: c_uint = 3;
const LERC_BLOB_HEADER_ALLOWANCE: usize = 512;
const LERC_INFO_LEN: usize = 11;
const LERC_MAGIC: &[u8; 6] = b"Lerc2 ";
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
const ZSTD_STAGE_LEN: usize = 16 * 1024;
const MAX_REUSABLE_BLOB_BUF: usize = 4 << 20;

// Indices into `lerc_getBlobInfo`'s `infoArray` matching `<Lerc_types.h>`.
const INFO_VERSION: usize = 0;
const INFO_DATA_TYPE: usize = 1;
const INFO_NDIM: usize = 2;
const INFO_NCOLS: usize = 3;
const INFO_NROWS: usize = 4;
const INFO_NBANDS: usize = 5;
const INFO_BLOB_SIZE: usize = 7;
const INFO_NMASKS: usize = 8;
const INFO_NDEPTH: usize = 9;
const INFO_NUSES_NODATA: usize = 10;

/// Sample scalar type codes matching `LercNS::DataType` in `<Lerc_types.h>`.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LercDataType {
    /// Signed 8-bit integer (`dt_char = 0`).
    Char = 0,
    /// Unsigned 8-bit integer (`dt_uchar = 1`).
    UChar = 1,
    /// Signed 16-bit integer (`dt_short = 2`).
    Short = 2,
    /// Unsigned 16-bit integer (`dt_ushort = 3`).
    UShort = 3,
    /// Signed 32-bit integer (`dt_int = 4`).
    Int = 4,
    /// Unsigned 32-bit integer (`dt_uint = 5`).
    UInt = 5,
    /// 32-bit IEEE 754 floating point (`dt_float = 6`).
    Float = 6,
    /// 64-bit IEEE 754 floating point (`dt_double = 7`).
    Double = 7,
}

impl LercDataType {
    /// Maps TIFF `BitsPerSample` and `SampleFormat` to the matching [`LercDataType`].
    pub fn from_tiff(bits_per_sample: u16, sample_format: u16) -> TiffResult<Self> {
        match (bits_per_sample, sample_format) {
            (8, SAMPLEFORMAT_INT) => Ok(Self::Char),
            (8, SAMPLEFORMAT_UINT) => Ok(Self::UChar),
            (16, SAMPLEFORMAT_INT) => Ok(Self::Short),
            (16, SAMPLEFORMAT_UINT) => Ok(Self::UShort),
            (32, SAMPLEFORMAT_INT) => Ok(Self::Int),
            (32, SAMPLEFORMAT_UINT) => Ok(Self::UInt),
            (32, SAMPLEFORMAT_IEEEFP) => Ok(Self::Float),
            (64, SAMPLEFORMAT_IEEEFP) => Ok(Self::Double),
            _ => Err(lerc_err(format!(
                "Unsupported LERC sample layout: BitsPerSample={bits_per_sample}, SampleFormat={sample_format}"
            ))),
        }
    }

    /// Returns the element size in bytes for this [`LercDataType`].
    pub const fn elem_size(self) -> usize {
        match self {
            Self::Char | Self::UChar => 1,
            Self::Short | Self::UShort => 2,
            Self::Int | Self::UInt | Self::Float => 4,
            Self::Double => 8,
        }
    }

    const fn is_float(self) -> bool {
        matches!(self, Self::Float | Self::Double)
    }
}

extern "C" {
    fn lerc_computeCompressedSizeForVersion(
        p_data: *const c_void,
        codec_version: c_int,
        data_type: c_uint,
        n_depth: c_int,
        n_cols: c_int,
        n_rows: c_int,
        n_bands: c_int,
        n_masks: c_int,
        p_valid_bytes: *const u8,
        max_z_err: f64,
        num_bytes: *mut c_uint,
    ) -> c_uint;

    fn lerc_encodeForVersion(
        p_data: *const c_void,
        codec_version: c_int,
        data_type: c_uint,
        n_depth: c_int,
        n_cols: c_int,
        n_rows: c_int,
        n_bands: c_int,
        n_masks: c_int,
        p_valid_bytes: *const u8,
        max_z_err: f64,
        p_out_buffer: *mut u8,
        out_buffer_size: c_uint,
        n_bytes_written: *mut c_uint,
    ) -> c_uint;

    fn lerc_getBlobInfo(
        p_lerc_blob: *const u8,
        blob_size: c_uint,
        info_array: *mut c_uint,
        data_range_array: *mut f64,
        info_array_size: c_int,
        data_range_array_size: c_int,
    ) -> c_uint;

    fn lerc_decode(
        p_lerc_blob: *const u8,
        blob_size: c_uint,
        n_masks: c_int,
        p_valid_bytes: *mut u8,
        n_depth: c_int,
        n_cols: c_int,
        n_rows: c_int,
        n_bands: c_int,
        data_type: c_uint,
        p_data: *mut c_void,
    ) -> c_uint;
}

/// RAII owner for a reusable `ZSTD_CCtx` inside [`LercCodec`].
struct LercZstdCCtx {
    ptr: NonNull<ZstdCCtx>,
    configured_level: Option<i32>,
}

// SAFETY: `ZSTD_CCtx` holds per-stream state with no thread affinity and `LercZstdCCtx` owns it.
unsafe impl Send for LercZstdCCtx {}

impl LercZstdCCtx {
    fn new() -> TiffResult<Self> {
        // SAFETY: `ZSTD_createCCtx` allocates a new context or returns null on OOM.
        let ptr = NonNull::new(unsafe { ZSTD_createCCtx() })
            .ok_or_else(|| lerc_err("ZSTD_createCCtx() returned NULL"))?;
        Ok(Self {
            ptr,
            configured_level: None,
        })
    }

    fn compress_into(
        &mut self,
        input: &[u8],
        level: i32,
        out: &mut Vec<u8>,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        if self.configured_level != Some(level) {
            // SAFETY: `self.ptr` is uniquely owned and `ZSTD_C_COMPRESSION_LEVEL` takes `c_int`.
            let prc = unsafe {
                ZSTD_CCtx_setParameter(self.ptr.as_ptr(), ZSTD_C_COMPRESSION_LEVEL, level as c_int)
            };
            check_zstd_res("ZSTD_CCtx_setParameter", prc)?;
            self.configured_level = Some(level);
        }

        // SAFETY: `ZSTD_compressBound` is a pure size calculation.
        let bound = unsafe { ZSTD_compressBound(input.len()) };
        check_zstd_res("ZSTD_compressBound", bound)?;

        let start = out.len();
        tracker.try_reserve_vec(out, bound, LERC_MODULE)?;
        let spare = out.spare_capacity_mut();
        // SAFETY: `self.ptr` is uniquely owned; `input` and `spare` are disjoint valid buffers.
        let written = unsafe {
            ZSTD_compress2(
                self.ptr.as_ptr(),
                spare.as_mut_ptr().cast::<c_void>(),
                spare.len(),
                input.as_ptr().cast::<c_void>(),
                input.len(),
            )
        };
        check_zstd_res("ZSTD_compress2", written)?;
        // SAFETY: `ZSTD_compress2` initialized `written` bytes in `spare`.
        unsafe {
            out.set_len(start + written);
        }
        Ok(())
    }
}

impl Drop for LercZstdCCtx {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was created by `ZSTD_createCCtx` and is freed once.
        unsafe {
            let _ = ZSTD_freeCCtx(self.ptr.as_ptr());
        }
    }
}

/// RAII owner for a reusable `ZSTD_DCtx` inside [`LercCodec`].
struct LercZstdDCtx {
    ptr: NonNull<ZstdDCtx>,
    window_log_max: Option<i32>,
}

// SAFETY: `ZSTD_DCtx` holds per-stream state with no thread affinity and `LercZstdDCtx` owns it.
unsafe impl Send for LercZstdDCtx {}

impl LercZstdDCtx {
    fn new() -> TiffResult<Self> {
        // SAFETY: `ZSTD_createDCtx` allocates a new context or returns null on OOM.
        let ptr = NonNull::new(unsafe { ZSTD_createDCtx() })
            .ok_or_else(|| lerc_err("ZSTD_createDCtx() returned NULL"))?;
        Ok(Self {
            ptr,
            window_log_max: None,
        })
    }

    fn prepare(&mut self, window_log_max: i32) -> TiffResult<()> {
        // SAFETY: `self.ptr` is uniquely owned; resetting session preserves sticky parameters.
        unsafe {
            let _ = ZSTD_DCtx_reset(self.ptr.as_ptr(), ZSTD_RESET_SESSION_ONLY);
        }
        if self.window_log_max != Some(window_log_max) {
            // SAFETY: `self.ptr` is uniquely owned and `window_log_max` is clamped to valid bounds.
            let prc = unsafe {
                ZSTD_DCtx_setParameter(
                    self.ptr.as_ptr(),
                    ZSTD_D_WINDOW_LOG_MAX,
                    window_log_max as c_int,
                )
            };
            check_zstd_res("ZSTD_DCtx_setParameter(windowLogMax)", prc)?;
            self.window_log_max = Some(window_log_max);
        }
        Ok(())
    }
}

impl Drop for LercZstdDCtx {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was created by `ZSTD_createDCtx` and is freed once.
        unsafe {
            let _ = ZSTD_freeDCtx(self.ptr.as_ptr());
        }
    }
}

#[derive(Default)]
struct LercRuntime {
    deflate_enc: Option<(i32, DeflateEncoder)>,
    deflate_dec: Option<InflateDecoder>,
    zstd_cctx: Option<LercZstdCCtx>,
    zstd_dctx: Option<LercZstdDCtx>,
    blob_buf: Vec<u8>,
}

struct BlobBufGuard<'a> {
    buf: &'a mut Vec<u8>,
    tracker: &'a mut AllocTracker,
    tracked: usize,
}

impl<'a> BlobBufGuard<'a> {
    fn new(buf: &'a mut Vec<u8>, tracker: &'a mut AllocTracker) -> Self {
        buf.clear();
        Self {
            buf,
            tracker,
            tracked: 0,
        }
    }

    fn reserve_for_use(&mut self, needed: usize) -> TiffResult<()> {
        if needed > self.tracked {
            let delta = needed - self.tracked;
            self.tracker.record_alloc(delta as isize, LERC_MODULE)?;
            self.tracked = needed;
        }
        if needed > self.buf.capacity() {
            let add = needed.saturating_sub(self.buf.len());
            self.buf
                .try_reserve_exact(add)
                .map_err(|_| TiffError::out_of_memory(LERC_MODULE, needed))?;
        }
        Ok(())
    }
}

impl Drop for BlobBufGuard<'_> {
    fn drop(&mut self) {
        self.tracker.record_free(self.tracked);
        self.buf.clear();
        let cap = self.buf.capacity();
        if cap > MAX_REUSABLE_BLOB_BUF
            || (self.tracker.max_single() > 0 && cap > self.tracker.max_single())
            || (self.tracker.max_cumulated() > 0 && cap > self.tracker.max_cumulated())
        {
            *self.buf = Vec::new();
        }
    }
}

fn lerc_err(message: impl Into<String>) -> TiffError {
    TiffError::Codec {
        scheme: COMPRESSION_LERC,
        message: message.into(),
    }
}

fn map_lerc_status(op: &str, status: c_uint) -> TiffResult<()> {
    if status == 0 {
        return Ok(());
    }
    let reason = match status {
        1 => "Failed",
        2 => "WrongParam",
        3 => "BufferTooSmall",
        4 => "NaN",
        5 => "HasNoData",
        _ => "UnknownError",
    };
    Err(lerc_err(format!("{op} failed: LERC error {status} ({reason})")))
}

fn zstd_err_str(code: usize) -> String {
    // SAFETY: `ZSTD_getErrorName` returns a static NUL-terminated C string for any `size_t`.
    let cstr = unsafe { CStr::from_ptr(ZSTD_getErrorName(code)) };
    cstr.to_string_lossy().into_owned()
}

fn check_zstd_res(op: &str, res: usize) -> TiffResult<()> {
    // SAFETY: `ZSTD_isError` inspects the `size_t` return code purely by value.
    if unsafe { ZSTD_isError(res) } != 0 {
        Err(lerc_err(format!("{op} failed: {}", zstd_err_str(res))))
    } else {
        Ok(())
    }
}

fn map_zlib_err(err: TiffError) -> TiffError {
    match err {
        TiffError::Codec { message, .. } => lerc_err(message),
        other => other,
    }
}

fn zstd_max_clevel() -> i32 {
    // SAFETY: `ZSTD_maxCLevel` takes no arguments and returns a constant integer.
    unsafe { ZSTD_maxCLevel() }
}

fn zstd_alloc_limit_error(tracker: &AllocTracker, requested: usize) -> TiffError {
    let max_single = tracker.max_single();
    let max_cum = tracker.max_cumulated();
    if max_single > 0 && requested > max_single {
        TiffError::single_alloc_limit(LERC_MODULE, requested, max_single)
    } else {
        TiffError::AllocationLimitExceeded {
            module: Cow::Borrowed(LERC_MODULE),
            requested,
            current: tracker.current_cumulated(),
            limit: max_cum,
            cumulated: true,
        }
    }
}

fn compute_zstd_window_log_max(tracker: &AllocTracker) -> TiffResult<(i32, bool)> {
    // SAFETY: `ZSTD_dParam_getBounds` inspects a constant enum value only.
    let bounds = unsafe { ZSTD_dParam_getBounds(ZSTD_D_WINDOW_LOG_MAX) };
    let (min_log, max_log) = (bounds.lower_bound, bounds.upper_bound);
    let max_single = tracker.max_single();
    let max_cum = tracker.max_cumulated();
    if max_single == 0 && max_cum == 0 {
        return Ok((
            DEFAULT_WINDOW_LOG_MAX.clamp(min_log as u32, max_log as u32) as i32,
            false,
        ));
    }

    let rem_cum = if max_cum > 0 {
        max_cum.saturating_sub(tracker.current_cumulated())
    } else {
        usize::MAX
    };
    let budget = if max_single > 0 {
        max_single.min(rem_cum)
    } else {
        rem_cum
    };

    let min_bytes = 1usize.checked_shl(min_log as u32).unwrap_or(usize::MAX);
    if budget < min_bytes {
        return Err(zstd_alloc_limit_error(tracker, min_bytes));
    }

    let log2 = budget.ilog2() as i32;
    Ok((log2.clamp(min_log, max_log), true))
}

fn parse_u32_val(tag: u32, val: &CodecFieldVal, name: &str) -> TiffResult<u32> {
    match *val {
        CodecFieldVal::U32(v) => Ok(v),
        CodecFieldVal::I32(v) if v >= 0 => Ok(v as u32),
        _ => Err(TiffError::InvalidTagValue {
            tag,
            message: format!("{name} requires a non-negative 32-bit integer"),
        }),
    }
}

fn parse_i32_val(tag: u32, val: &CodecFieldVal, name: &str) -> TiffResult<i32> {
    match *val {
        CodecFieldVal::I32(v) => Ok(v),
        CodecFieldVal::U32(v) => i32::try_from(v).map_err(|_| TiffError::InvalidTagValue {
            tag,
            message: format!("{name} value {v} out of i32 range"),
        }),
        _ => Err(TiffError::InvalidTagValue {
            tag,
            message: format!("{name} requires an integer value"),
        }),
    }
}

fn validate_lerc_version(tag: u32, version: u32) -> TiffResult<()> {
    if version != LERC_VERSION_2_4 as u32 {
        return Err(TiffError::InvalidTagValue {
            tag,
            message: format!("Unsupported LERC version {version} (expected {LERC_VERSION_2_4})"),
        });
    }
    Ok(())
}

fn validate_add_compression(tag: u32, add_comp: u32) -> TiffResult<()> {
    if add_comp > LERC_ADD_COMPRESSION_ZSTD as u32 {
        return Err(TiffError::InvalidTagValue {
            tag,
            message: format!("Unsupported LERC additional compression {add_comp} (expected 0..=2)"),
        });
    }
    Ok(())
}

fn effective_bomb_guard(cfg: &LercConfig, tracker: &AllocTracker) -> CompressionBombGuard {
    let max_decoded = match (cfg.max_decoded_bytes, tracker.max_single()) {
        (0, 0) => 0,
        (a, 0) => a,
        (0, b) => b,
        (a, b) => a.min(b),
    };
    CompressionBombGuard::new(cfg.max_ratio, max_decoded)
}

fn is_valid_zlib_header(input: &[u8]) -> bool {
    if input.len() < 2 {
        return false;
    }
    let cmf = input[0];
    let flg = input[1];
    (cmf & 0x0f) == 8 && ((u16::from(cmf) * 256 + u16::from(flg)) % 31) == 0
}

fn detect_add_compression(input: &[u8]) -> u32 {
    if input.starts_with(LERC_MAGIC) {
        LERC_ADD_COMPRESSION_NONE as u32
    } else if input.starts_with(&ZSTD_MAGIC) {
        LERC_ADD_COMPRESSION_ZSTD as u32
    } else if is_valid_zlib_header(input) {
        LERC_ADD_COMPRESSION_DEFLATE as u32
    } else {
        LERC_ADD_COMPRESSION_NONE as u32
    }
}

fn compute_lerc_blob_cap(
    expected_decoded_bytes: usize,
    mask_bytes: usize,
    input_len: usize,
    guard: &CompressionBombGuard,
    tracker: &AllocTracker,
) -> usize {
    let mut cap = expected_decoded_bytes
        .saturating_add(expected_decoded_bytes / 3)
        .saturating_add(mask_bytes)
        .saturating_add(4096);
    if let Some(lim) = guard.effective_limit(input_len) {
        let lim_usize = usize::try_from(lim).unwrap_or(usize::MAX);
        cap = cap.min(lim_usize.saturating_add(LERC_BLOB_HEADER_ALLOWANCE));
    }
    if tracker.max_single() > 0 {
        cap = cap.min(tracker.max_single());
    }
    if tracker.max_cumulated() > 0 {
        let rem = tracker.max_cumulated().saturating_sub(tracker.current_cumulated());
        cap = cap.min(rem);
    }
    cap.max(expected_decoded_bytes)
}

fn map_zstd_stream_err(
    code: usize,
    window_log_max: i32,
    limited_by_tracker: bool,
    tracker: &AllocTracker,
) -> TiffError {
    // SAFETY: `ZSTD_getErrorCode` inspects an integer code only.
    let err_code = unsafe { ZSTD_getErrorCode(code) };
    if err_code == ZSTD_ERROR_FRAME_PARAMETER_WINDOW_TOO_LARGE && limited_by_tracker {
        let min_excess = 1usize
            .checked_shl((window_log_max as u32).saturating_add(1))
            .unwrap_or(usize::MAX);
        return zstd_alloc_limit_error(tracker, min_excess);
    }
    lerc_err(format!("ZSTD_decompressStream failed: {}", zstd_err_str(code)))
}

fn decompress_zstd_into_guard(
    dctx_slot: &mut Option<LercZstdDCtx>,
    input: &[u8],
    cap: usize,
    guard: &CompressionBombGuard,
    blob: &mut BlobBufGuard<'_>,
) -> TiffResult<usize> {
    if input.len() < 4 {
        return Err(lerc_err("Truncated ZSTD payload inside LERC chunk"));
    }
    // SAFETY: `input` is at least 4 readable bytes.
    let fcs = unsafe { ZSTD_getFrameContentSize(input.as_ptr().cast::<c_void>(), input.len()) };
    if fcs == ZSTD_CONTENTSIZE_ERROR {
        return Err(lerc_err("Invalid ZSTD frame header inside LERC chunk"));
    }
    if fcs != ZSTD_CONTENTSIZE_UNKNOWN {
        if fcs > cap as u64 {
            return Err(TiffError::CompressionBomb {
                decoded: fcs,
                limit: cap as u64,
            });
        }
        guard.check_output(input.len(), fcs)?;
        if fcs == 0 {
            return Err(lerc_err("Empty ZSTD payload inside LERC chunk"));
        }
    }

    let (window_log_max, limited_by_tracker) = compute_zstd_window_log_max(blob.tracker)?;
    let dctx = match dctx_slot {
        Some(d) => d,
        None => dctx_slot.insert(LercZstdDCtx::new()?),
    };
    dctx.prepare(window_log_max)?;

    let mut in_buf = ZstdInBuffer {
        src: input.as_ptr().cast::<c_void>(),
        size: input.len(),
        pos: 0,
    };

    if fcs != ZSTD_CONTENTSIZE_UNKNOWN {
        let exact = fcs as usize;
        blob.reserve_for_use(exact)?;
        let spare = blob.buf.spare_capacity_mut();
        let mut out_buf = ZstdOutBuffer {
            dst: spare.as_mut_ptr().cast::<c_void>(),
            size: exact,
            pos: 0,
        };
        loop {
            let prev_in = in_buf.pos;
            let prev_out = out_buf.pos;
            // SAFETY: `dctx.ptr` is initialized; `in_buf` and `out_buf` describe disjoint buffers.
            let rc = unsafe { ZSTD_decompressStream(dctx.ptr.as_ptr(), &mut out_buf, &mut in_buf) };
            // SAFETY: `ZSTD_isError` inspects `rc` by value only.
            if unsafe { ZSTD_isError(rc) } != 0 {
                return Err(map_zstd_stream_err(
                    rc,
                    window_log_max,
                    limited_by_tracker,
                    blob.tracker,
                ));
            }
            let produced = out_buf.pos - prev_out;
            guard.check_output(input.len(), out_buf.pos as u64)?;
            if rc == 0 {
                let total = out_buf.pos;
                // SAFETY: `ZSTD_decompressStream` initialized `total <= exact` bytes in `spare`.
                unsafe {
                    blob.buf.set_len(total);
                }
                return Ok(total);
            }
            if in_buf.pos == prev_in && produced == 0 {
                return Err(lerc_err("Truncated or stalled ZSTD frame inside LERC chunk"));
            }
        }
    }

    let mut stage = [0_u8; ZSTD_STAGE_LEN];
    loop {
        let prev_in = in_buf.pos;
        let mut out_buf = ZstdOutBuffer {
            dst: stage.as_mut_ptr().cast::<c_void>(),
            size: stage.len(),
            pos: 0,
        };
        // SAFETY: `dctx.ptr` is initialized; `in_buf` bounds `input` and `out_buf` bounds `stage`.
        let rc = unsafe { ZSTD_decompressStream(dctx.ptr.as_ptr(), &mut out_buf, &mut in_buf) };
        // SAFETY: `ZSTD_isError` inspects `rc` by value only.
        if unsafe { ZSTD_isError(rc) } != 0 {
            return Err(map_zstd_stream_err(
                rc,
                window_log_max,
                limited_by_tracker,
                blob.tracker,
            ));
        }

        let produced = out_buf.pos;
        if produced > 0 {
            let new_total = blob.buf.len().saturating_add(produced);
            if new_total > cap {
                return Err(TiffError::CompressionBomb {
                    decoded: new_total as u64,
                    limit: cap as u64,
                });
            }
            guard.check_output(input.len(), new_total as u64)?;
            blob.reserve_for_use(new_total)?;
            blob.buf.extend_from_slice(&stage[..produced]);
        }

        if rc == 0 {
            return Ok(blob.buf.len());
        }
        if in_buf.pos == prev_in && produced == 0 {
            return Err(lerc_err("Truncated or stalled ZSTD frame inside LERC chunk"));
        }
    }
}

fn validate_chunk_layout(chunk: &ChunkInfo) -> TiffResult<(LercDataType, c_int, c_int, c_int, usize)> {
    if chunk.width == 0 || chunk.rows == 0 {
        return Err(lerc_err("LERC width and rows must be non-zero"));
    }
    if !matches!(
        chunk.planar_config,
        PLANARCONFIG_CONTIG | PLANARCONFIG_SEPARATE
    ) {
        return Err(lerc_err(format!(
            "Unsupported LERC PlanarConfig {}",
            chunk.planar_config
        )));
    }
    if chunk.samples_per_pixel == 0 {
        return Err(lerc_err("LERC SamplesPerPixel must be non-zero"));
    }
    let dt = LercDataType::from_tiff(chunk.bits_per_sample, chunk.sample_format)?;
    let n_depth_usize = chunk.effective_stride();
    let n_cols =
        c_int::try_from(chunk.width).map_err(|_| lerc_err("LERC width exceeds c_int"))?;
    let n_rows = c_int::try_from(chunk.rows).map_err(|_| lerc_err("LERC rows exceeds c_int"))?;
    let n_depth = n_depth_usize as c_int;
    let total_elems = (chunk.width as usize)
        .checked_mul(chunk.rows as usize)
        .and_then(|v| v.checked_mul(n_depth_usize))
        .ok_or_else(|| lerc_err("LERC element count overflow"))?;
    let expected_bytes = total_elems
        .checked_mul(dt.elem_size())
        .ok_or_else(|| lerc_err("LERC byte size overflow"))?;
    Ok((dt, n_depth, n_cols, n_rows, expected_bytes))
}

fn validate_dir_layout(dir: &CodecDirSnapshot) -> TiffResult<()> {
    let _ = LercDataType::from_tiff(dir.bits_per_sample, dir.sample_format)?;
    if dir.samples_per_pixel == 0 {
        return Err(lerc_err("LERC SamplesPerPixel must be non-zero"));
    }
    if !matches!(
        dir.planar_config,
        PLANARCONFIG_CONTIG | PLANARCONFIG_SEPARATE
    ) {
        return Err(lerc_err(format!(
            "Unsupported LERC PlanarConfig {}",
            dir.planar_config
        )));
    }
    Ok(())
}

fn alloc_aligned_u64(
    byte_len: usize,
    tracker: &mut AllocTracker,
) -> TiffResult<(Vec<u64>, usize)> {
    let words = byte_len.div_ceil(8).max(1);
    let mut vec = Vec::new();
    let tracked = tracker.try_reserve_vec(&mut vec, words, LERC_MODULE)?;
    vec.resize(words, 0);
    Ok((vec, tracked))
}

fn alloc_tracked_u8(len: usize, tracker: &mut AllocTracker) -> TiffResult<(Vec<u8>, usize)> {
    let buf = tracker.alloc_bytes(len as isize, LERC_MODULE)?;
    Ok((buf, len))
}

/// Configuration for [`LercCodec`] (`COMPRESSION_LERC = 34887`).
#[derive(Debug, Clone, PartialEq)]
pub struct LercConfig {
    /// LERC codec version (`TIFFTAG_LERC_VERSION = 65565`, default `4` = `LERC_VERSION_2_4`).
    pub version: u32,
    /// Additional compression wrapper (`TIFFTAG_LERC_ADD_COMPRESSION = 65566`, `0..=2`, default `0`).
    pub add_compression: u32,
    /// Maximum allowed per-pixel error (`TIFFTAG_LERC_MAXZERROR = 65567`, `0.0` = lossless).
    pub max_z_error: f64,
    /// Zlib level when `add_compression == 1` (`TIFFTAG_ZIPQUALITY = 65557`, `-1..=12`, default `-1`).
    pub zip_quality: i32,
    /// Zstd level when `add_compression == 2` (`TIFFTAG_ZSTD_LEVEL = 65564`, default `9`).
    pub zstd_level: i32,
    /// Optional compression-bomb ratio guard (`0` = disabled).
    pub max_ratio: u64,
    /// Optional compression-bomb absolute decoded-byte limit (`0` = disabled).
    pub max_decoded_bytes: usize,
}

impl Default for LercConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl LercConfig {
    /// Creates a [`LercConfig`] with LibTIFF defaults (`version = 4`, `add_compression = 0`,
    /// `max_z_error = 0.0`, `zip_quality = -1`, `zstd_level = 9`).
    pub const fn new() -> Self {
        Self {
            version: LERC_VERSION_2_4 as u32,
            add_compression: LERC_ADD_COMPRESSION_NONE as u32,
            max_z_error: 0.0,
            zip_quality: ZLIB_DEFAULT_COMPRESSION,
            zstd_level: LERC_DEFAULT_ZSTD_LEVEL,
            max_ratio: 0,
            max_decoded_bytes: 0,
        }
    }

    /// Builder setter for [`Self::version`].
    pub const fn with_version(mut self, version: u32) -> Self {
        self.version = version;
        self
    }

    /// Builder setter for [`Self::add_compression`].
    pub const fn with_add_compression(mut self, add_compression: u32) -> Self {
        self.add_compression = add_compression;
        self
    }

    /// Builder setter for [`Self::max_z_error`].
    pub const fn with_max_z_error(mut self, max_z_error: f64) -> Self {
        self.max_z_error = max_z_error;
        self
    }

    /// Builder setter for [`Self::zip_quality`].
    pub const fn with_zip_quality(mut self, zip_quality: i32) -> Self {
        self.zip_quality = zip_quality;
        self
    }

    /// Builder setter for [`Self::zstd_level`].
    pub const fn with_zstd_level(mut self, zstd_level: i32) -> Self {
        self.zstd_level = zstd_level;
        self
    }

    /// Builder setter for [`Self::max_ratio`].
    pub const fn with_max_ratio(mut self, max_ratio: u64) -> Self {
        self.max_ratio = max_ratio;
        self
    }

    /// Builder setter for [`Self::max_decoded_bytes`].
    pub const fn with_max_decoded_bytes(mut self, max_decoded_bytes: usize) -> Self {
        self.max_decoded_bytes = max_decoded_bytes;
        self
    }

    /// Validates all fields in this [`LercConfig`].
    pub fn validate(&self) -> TiffResult<()> {
        validate_lerc_version(TIFFTAG_LERC_VERSION, self.version)?;
        validate_add_compression(TIFFTAG_LERC_ADD_COMPRESSION, self.add_compression)?;
        if !self.max_z_error.is_finite() || self.max_z_error < 0.0 {
            return Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_LERC_MAXZERROR,
                message: format!(
                    "Invalid LERC maxZError {} (expected finite >= 0.0)",
                    self.max_z_error
                ),
            });
        }
        if !(-1..=12).contains(&self.zip_quality) {
            return Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_ZIPQUALITY,
                message: format!(
                    "Invalid LERC ZipQuality {} (expected -1..=12)",
                    self.zip_quality
                ),
            });
        }
        let max_z = zstd_max_clevel();
        if !(1..=max_z).contains(&self.zstd_level) {
            return Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_ZSTD_LEVEL,
                message: format!(
                    "Invalid LERC ZSTD level {} (expected 1..={max_z})",
                    self.zstd_level
                ),
            });
        }
        Ok(())
    }

    /// Handles `TIFFTAG_LERC_PARAMETERS`, `TIFFTAG_LERC_VERSION`, `TIFFTAG_LERC_ADD_COMPRESSION`,
    /// `TIFFTAG_LERC_MAXZERROR`, `TIFFTAG_ZIPQUALITY`, and `TIFFTAG_ZSTD_LEVEL`.
    pub fn vset_field(&mut self, tag: u32, val: &CodecFieldVal) -> TiffResult<bool> {
        match tag {
            TIFFTAG_LERC_PARAMETERS => {
                let slice = val.as_u32_slice().ok_or_else(|| TiffError::InvalidTagValue {
                    tag,
                    message: "LercParameters requires LONG[2] slice".into(),
                })?;
                if slice.len() != 2 {
                    return Err(TiffError::InvalidTagValue {
                        tag,
                        message: format!("LercParameters requires 2 elements, got {}", slice.len()),
                    });
                }
                validate_lerc_version(tag, slice[0])?;
                validate_add_compression(tag, slice[1])?;
                self.version = slice[0];
                self.add_compression = slice[1];
                Ok(true)
            }
            TIFFTAG_LERC_VERSION => {
                let v = parse_u32_val(tag, val, "LercVersion")?;
                validate_lerc_version(tag, v)?;
                self.version = v;
                Ok(true)
            }
            TIFFTAG_LERC_ADD_COMPRESSION => {
                let c = parse_u32_val(tag, val, "LercAdditionalCompression")?;
                validate_add_compression(tag, c)?;
                self.add_compression = c;
                Ok(true)
            }
            TIFFTAG_LERC_MAXZERROR => {
                let z = val.as_f64().ok_or_else(|| TiffError::InvalidTagValue {
                    tag,
                    message: "LercMaximumError requires f64 value".into(),
                })?;
                if !z.is_finite() || z < 0.0 {
                    return Err(TiffError::InvalidTagValue {
                        tag,
                        message: format!("Invalid LercMaximumError {z} (expected finite >= 0.0)"),
                    });
                }
                self.max_z_error = z;
                Ok(true)
            }
            TIFFTAG_ZIPQUALITY => {
                let q = parse_i32_val(tag, val, "ZipQuality")?;
                if !(-1..=12).contains(&q) {
                    return Err(TiffError::InvalidTagValue {
                        tag,
                        message: format!("Invalid ZipQuality {q} (expected -1..=12)"),
                    });
                }
                self.zip_quality = q;
                Ok(true)
            }
            TIFFTAG_ZSTD_LEVEL => {
                let lvl = parse_i32_val(tag, val, "ZSTD level")?;
                let max_z = zstd_max_clevel();
                if !(1..=max_z).contains(&lvl) {
                    return Err(TiffError::InvalidTagValue {
                        tag,
                        message: format!("Invalid ZSTD level {lvl} (expected 1..={max_z})"),
                    });
                }
                self.zstd_level = lvl;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Retrieves LERC tags and pseudo-tags.
    pub fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        match tag {
            TIFFTAG_LERC_PARAMETERS => {
                Some(CodecFieldVal::U32Slice(vec![self.version, self.add_compression]))
            }
            TIFFTAG_LERC_VERSION => Some(CodecFieldVal::U32(self.version)),
            TIFFTAG_LERC_ADD_COMPRESSION => Some(CodecFieldVal::U32(self.add_compression)),
            TIFFTAG_LERC_MAXZERROR => Some(CodecFieldVal::F64(self.max_z_error)),
            TIFFTAG_ZIPQUALITY => Some(CodecFieldVal::I32(self.zip_quality)),
            TIFFTAG_ZSTD_LEVEL => Some(CodecFieldVal::I32(self.zstd_level)),
            _ => None,
        }
    }
}

#[derive(Default)]
struct LercEncodePrepared {
    u64_buf: Option<(Vec<u64>, usize)>,
    u8_buf: Option<(Vec<u8>, usize)>,
    mask_buf: Option<(Vec<u8>, usize)>,
    n_depth: c_int,
    n_bands: c_int,
    n_masks: c_int,
}

impl LercEncodePrepared {
    fn data_ptr(&self, fallback_input: *const u8) -> *const c_void {
        if let Some((buf, _)) = &self.u64_buf {
            buf.as_ptr().cast::<c_void>()
        } else if let Some((buf, _)) = &self.u8_buf {
            buf.as_ptr().cast::<c_void>()
        } else {
            fallback_input.cast::<c_void>()
        }
    }

    fn mask_ptr(&self) -> *const u8 {
        match &self.mask_buf {
            Some((buf, _)) => buf.as_ptr(),
            None => ptr::null(),
        }
    }

    fn release(self, tracker: &mut AllocTracker) {
        if let Some((_, tracked)) = self.u64_buf {
            tracker.record_free(tracked);
        }
        if let Some((_, tracked)) = self.u8_buf {
            tracker.record_free(tracked);
        }
        if let Some((_, tracked)) = self.mask_buf {
            tracker.record_free(tracked);
        }
    }
}

fn float_sample_is_nan(bytes: &[u8], dt: LercDataType) -> bool {
    match dt {
        LercDataType::Float => f32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]).is_nan(),
        _ => f64::from_ne_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])
        .is_nan(),
    }
}

fn prepare_float_nan_encode(
    input: &[u8],
    dt: LercDataType,
    n_depth: c_int,
    nb_pixels: usize,
    expected_bytes: usize,
    tracker: &mut AllocTracker,
) -> TiffResult<Option<LercEncodePrepared>> {
    let elem_sz = dt.elem_size();
    let depth_usize = n_depth as usize;
    let pix_bytes = depth_usize * elem_sz;
    let mut any_nan = false;
    let mut uniform_per_pixel = true;

    for pix in input[..expected_bytes].chunks_exact(pix_bytes) {
        let mut nan_count = 0usize;
        for sample in pix.chunks_exact(elem_sz) {
            if float_sample_is_nan(sample, dt) {
                nan_count += 1;
            }
        }
        if nan_count > 0 {
            any_nan = true;
            if nan_count != depth_usize {
                uniform_per_pixel = false;
                break;
            }
        }
    }

    if !any_nan {
        return Ok(None);
    }

    let mut prepared = LercEncodePrepared::default();
    if depth_usize == 1 || uniform_per_pixel {
        let (mut mask, tracked_mask) = alloc_tracked_u8(nb_pixels, tracker)?;
        for (p, pix) in input[..expected_bytes].chunks_exact(pix_bytes).enumerate() {
            mask[p] = u8::from(!float_sample_is_nan(&pix[..elem_sz], dt));
        }
        prepared.mask_buf = Some((mask, tracked_mask));
        if !(input.as_ptr() as usize).is_multiple_of(elem_sz) {
            let aligned = match alloc_aligned_u64(expected_bytes, tracker) {
                Ok(v) => v,
                Err(e) => {
                    prepared.release(tracker);
                    return Err(e);
                }
            };
            let (mut buf, tracked) = aligned;
            // SAFETY: `buf` spans at least `expected_bytes` writable bytes.
            let dst = unsafe {
                std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<u8>(), expected_bytes)
            };
            dst.copy_from_slice(&input[..expected_bytes]);
            prepared.u64_buf = Some((buf, tracked));
        }
        prepared.n_depth = n_depth;
        prepared.n_bands = 1;
        prepared.n_masks = 1;
        return Ok(Some(prepared));
    }

    let (mask, tracked_mask) = alloc_tracked_u8(nb_pixels * depth_usize, tracker)?;
    prepared.mask_buf = Some((mask, tracked_mask));
    let (mut planar_u64, tracked_planar) = match alloc_aligned_u64(expected_bytes, tracker) {
        Ok(v) => v,
        Err(e) => {
            prepared.release(tracker);
            return Err(e);
        }
    };
    let mask_ref = &mut prepared.mask_buf.as_mut().expect("mask just set").0;
    // SAFETY: `planar_u64` spans at least `expected_bytes` writable bytes.
    let planar_bytes = unsafe {
        std::slice::from_raw_parts_mut(planar_u64.as_mut_ptr().cast::<u8>(), expected_bytes)
    };
    for (p, pix) in input[..expected_bytes].chunks_exact(pix_bytes).enumerate() {
        for b in 0..depth_usize {
            let src = &pix[b * elem_sz..(b + 1) * elem_sz];
            let dst_off = (b * nb_pixels + p) * elem_sz;
            planar_bytes[dst_off..dst_off + elem_sz].copy_from_slice(src);
            mask_ref[b * nb_pixels + p] = u8::from(!float_sample_is_nan(src, dt));
        }
    }
    prepared.u64_buf = Some((planar_u64, tracked_planar));
    prepared.n_depth = 1;
    prepared.n_bands = n_depth;
    prepared.n_masks = n_depth;
    Ok(Some(prepared))
}

fn prepare_unassoc_alpha_encode(
    input: &[u8],
    n_depth: c_int,
    nb_pixels: usize,
    expected_bytes: usize,
    tracker: &mut AllocTracker,
) -> TiffResult<Option<LercEncodePrepared>> {
    let depth_usize = n_depth as usize;
    let color_ch = depth_usize - 1;
    let mut any_zero = false;
    for pix in input[..expected_bytes].chunks_exact(depth_usize) {
        match pix[color_ch] {
            0 => any_zero = true,
            255 => {}
            _ => return Ok(None),
        }
    }

    let mut prepared = LercEncodePrepared::default();
    let (mut color_buf, tracked_color) = alloc_tracked_u8(nb_pixels * color_ch, tracker)?;
    for (p, pix) in input[..expected_bytes].chunks_exact(depth_usize).enumerate() {
        color_buf[p * color_ch..(p + 1) * color_ch].copy_from_slice(&pix[..color_ch]);
    }
    prepared.u8_buf = Some((color_buf, tracked_color));
    prepared.n_depth = color_ch as c_int;
    prepared.n_bands = 1;
    if any_zero {
        let (mut mask, tracked_mask) = match alloc_tracked_u8(nb_pixels, tracker) {
            Ok(v) => v,
            Err(e) => {
                prepared.release(tracker);
                return Err(e);
            }
        };
        for (p, pix) in input[..expected_bytes].chunks_exact(depth_usize).enumerate() {
            mask[p] = u8::from(pix[color_ch] != 0);
        }
        prepared.mask_buf = Some((mask, tracked_mask));
        prepared.n_masks = 1;
    } else {
        prepared.n_masks = 0;
    }
    Ok(Some(prepared))
}

fn prepare_lerc_encode(
    input: &[u8],
    dt: LercDataType,
    n_depth: c_int,
    nb_pixels: usize,
    expected_bytes: usize,
    allow_alpha_opt: bool,
    tracker: &mut AllocTracker,
) -> TiffResult<LercEncodePrepared> {
    if dt.is_float() {
        if let Some(prep) =
            prepare_float_nan_encode(input, dt, n_depth, nb_pixels, expected_bytes, tracker)?
        {
            return Ok(prep);
        }
    } else if allow_alpha_opt && dt == LercDataType::UChar && n_depth > 1 {
        if let Some(prep) =
            prepare_unassoc_alpha_encode(input, n_depth, nb_pixels, expected_bytes, tracker)?
        {
            return Ok(prep);
        }
    }

    let mut prepared = LercEncodePrepared {
        n_depth,
        n_bands: 1,
        n_masks: 0,
        ..Default::default()
    };
    let align = dt.elem_size();
    if !(input.as_ptr() as usize).is_multiple_of(align) {
        let (mut buf, tracked) = alloc_aligned_u64(expected_bytes, tracker)?;
        // SAFETY: `buf` spans at least `expected_bytes` writable bytes.
        let dst = unsafe {
            std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<u8>(), expected_bytes)
        };
        dst.copy_from_slice(&input[..expected_bytes]);
        prepared.u64_buf = Some((buf, tracked));
    }
    Ok(prepared)
}

fn reserve_encode_target(
    target: &mut Vec<u8>,
    start: usize,
    needed_from_start: usize,
    tracker: &mut AllocTracker,
    tracked_cap: Option<&mut usize>,
) -> TiffResult<()> {
    match tracked_cap {
        Some(tracked) => {
            if needed_from_start > *tracked {
                let delta = needed_from_start - *tracked;
                tracker.record_alloc(delta as isize, LERC_MODULE)?;
                *tracked = needed_from_start;
            }
            if start + needed_from_start > target.capacity() {
                let add = (start + needed_from_start).saturating_sub(target.len());
                target
                    .try_reserve_exact(add)
                    .map_err(|_| TiffError::out_of_memory(LERC_MODULE, needed_from_start))?;
            }
            Ok(())
        }
        None => {
            tracker.try_reserve_vec(target, needed_from_start, LERC_MODULE)?;
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn encode_raw_lerc_into_spare(
    data_ptr: *const c_void,
    dt: LercDataType,
    n_depth: c_int,
    n_cols: c_int,
    n_rows: c_int,
    n_bands: c_int,
    n_masks: c_int,
    mask_ptr: *const u8,
    cfg: &LercConfig,
    initial_cap: usize,
    out: &mut Vec<u8>,
    tracker: &mut AllocTracker,
    mut tracked_cap: Option<&mut usize>,
) -> TiffResult<usize> {
    let start = out.len();
    reserve_encode_target(out, start, initial_cap, tracker, tracked_cap.as_deref_mut())?;
    let spare = out.spare_capacity_mut();
    let avail = spare.len();
    let avail_u32 = c_uint::try_from(avail).unwrap_or(c_uint::MAX);
    let mut written: c_uint = 0;

    // SAFETY: `data_ptr` is aligned to `dt.elem_size()` and covers `n_cols * n_rows * n_depth * n_bands`
    // readable elements; `mask_ptr` is null when `n_masks == 0` or covers `n_cols * n_rows * n_masks` bytes;
    // `spare` has `avail_u32` writable bytes.
    let mut status = unsafe {
        lerc_encodeForVersion(
            data_ptr,
            cfg.version as c_int,
            dt as c_uint,
            n_depth,
            n_cols,
            n_rows,
            n_bands,
            n_masks,
            mask_ptr,
            cfg.max_z_error,
            spare.as_mut_ptr().cast::<u8>(),
            avail_u32,
            &mut written,
        )
    };

    if status == LERC_STATUS_BUFFER_TOO_SMALL {
        let mut exact_bytes: c_uint = 0;
        // SAFETY: Same validated pointers as above; `exact_bytes` receives exact required length.
        let sz_status = unsafe {
            lerc_computeCompressedSizeForVersion(
                data_ptr,
                cfg.version as c_int,
                dt as c_uint,
                n_depth,
                n_cols,
                n_rows,
                n_bands,
                n_masks,
                mask_ptr,
                cfg.max_z_error,
                &mut exact_bytes,
            )
        };
        map_lerc_status("lerc_computeCompressedSizeForVersion", sz_status)?;
        let exact = exact_bytes as usize;
        if exact <= avail {
            return Err(lerc_err("LERC BufferTooSmall despite sufficient capacity"));
        }
        reserve_encode_target(out, start, exact, tracker, tracked_cap)?;
        let retry_spare = out.spare_capacity_mut();
        let retry_u32 = c_uint::try_from(retry_spare.len()).unwrap_or(c_uint::MAX);
        written = 0;
        // SAFETY: `retry_spare` now holds at least `exact` writable bytes.
        status = unsafe {
            lerc_encodeForVersion(
                data_ptr,
                cfg.version as c_int,
                dt as c_uint,
                n_depth,
                n_cols,
                n_rows,
                n_bands,
                n_masks,
                mask_ptr,
                cfg.max_z_error,
                retry_spare.as_mut_ptr().cast::<u8>(),
                retry_u32,
                &mut written,
            )
        };
    }

    map_lerc_status("lerc_encodeForVersion", status)?;
    let written_usize = written as usize;
    // SAFETY: `lerc_encodeForVersion` succeeded and initialized `written_usize` bytes in `out` spare capacity.
    unsafe {
        out.set_len(start + written_usize);
    }
    Ok(written_usize)
}

#[allow(clippy::too_many_arguments)]
fn encode_lerc_inner(
    input: &[u8],
    out: &mut Vec<u8>,
    chunk: &ChunkInfo,
    cfg: &LercConfig,
    allow_alpha_opt: bool,
    runtime: &mut LercRuntime,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    cfg.validate()?;
    let (dt, n_depth, n_cols, n_rows, expected_bytes) = validate_chunk_layout(chunk)?;
    if input.len() < expected_bytes {
        return Err(lerc_err(format!(
            "LERC input buffer too small: need {expected_bytes} bytes, got {}",
            input.len()
        )));
    }

    let nb_pixels = (n_cols as usize) * (n_rows as usize);
    let prepared = prepare_lerc_encode(
        input,
        dt,
        n_depth,
        nb_pixels,
        expected_bytes,
        allow_alpha_opt,
        tracker,
    )?;
    let data_ptr = prepared.data_ptr(input.as_ptr());
    let mask_ptr = prepared.mask_ptr();
    let mask_bytes = (prepared.n_masks as usize).saturating_mul(nb_pixels);
    let initial_cap = 256_usize
        .saturating_add(expected_bytes)
        .saturating_add(expected_bytes / 3)
        .saturating_add(mask_bytes);

    let res = if cfg.add_compression as i32 == LERC_ADD_COMPRESSION_NONE {
        encode_raw_lerc_into_spare(
            data_ptr,
            dt,
            prepared.n_depth,
            n_cols,
            n_rows,
            prepared.n_bands,
            prepared.n_masks,
            mask_ptr,
            cfg,
            initial_cap,
            out,
            tracker,
            None,
        )
        .map(|_| ())
    } else {
        let mut blob_guard = BlobBufGuard::new(&mut runtime.blob_buf, tracker);
        let written = encode_raw_lerc_into_spare(
            data_ptr,
            dt,
            prepared.n_depth,
            n_cols,
            n_rows,
            prepared.n_bands,
            prepared.n_masks,
            mask_ptr,
            cfg,
            initial_cap,
            blob_guard.buf,
            blob_guard.tracker,
            Some(&mut blob_guard.tracked),
        )?;
        let blob_slice = &blob_guard.buf[..written];
        match cfg.add_compression as i32 {
            LERC_ADD_COMPRESSION_DEFLATE => {
                let level = cfg.zip_quality.min(ZLIB_BEST_COMPRESSION);
                let enc = match &mut runtime.deflate_enc {
                    Some((cached, enc)) if *cached == level => enc,
                    slot => {
                        let new_enc = DeflateEncoder::new(level).map_err(map_zlib_err)?;
                        &mut slot.insert((level, new_enc)).1
                    }
                };
                enc.compress_into(blob_slice, out, blob_guard.tracker)
                    .map_err(map_zlib_err)
            }
            _ => {
                let cctx = match &mut runtime.zstd_cctx {
                    Some(c) => c,
                    None => runtime.zstd_cctx.insert(LercZstdCCtx::new()?),
                };
                cctx.compress_into(blob_slice, cfg.zstd_level, out, blob_guard.tracker)
            }
        }
    };

    prepared.release(tracker);
    res
}

/// Encodes a contiguous chunk of typed pixels into a LERC (plus optional Deflate/Zstd wrapper)
/// payload, appending onto `out` and accounting allocations in `tracker`.
pub fn encode_lerc(
    input: &[u8],
    out: &mut Vec<u8>,
    chunk: &ChunkInfo,
    cfg: &LercConfig,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    let mut runtime = LercRuntime::default();
    encode_lerc_inner(input, out, chunk, cfg, false, &mut runtime, tracker)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecodeLayout {
    Direct,
    PlanarBands,
    AlphaMaskOpt,
}

#[derive(Default)]
struct DecodeScratch {
    mask_buf: Option<(Vec<u8>, usize)>,
    planar_buf: Option<(Vec<u64>, usize)>,
    color_buf: Option<(Vec<u8>, usize)>,
    aligned_buf: Option<(Vec<u64>, usize)>,
}

impl DecodeScratch {
    fn release(self, tracker: &mut AllocTracker) {
        if let Some((_, t)) = self.mask_buf {
            tracker.record_free(t);
        }
        if let Some((_, t)) = self.planar_buf {
            tracker.record_free(t);
        }
        if let Some((_, t)) = self.color_buf {
            tracker.record_free(t);
        }
        if let Some((_, t)) = self.aligned_buf {
            tracker.record_free(t);
        }
    }
}

fn write_quiet_nan(dst: &mut [u8], dt: LercDataType) {
    match dt {
        LercDataType::Float => dst.copy_from_slice(&f32::NAN.to_ne_bytes()),
        _ => dst.copy_from_slice(&f64::NAN.to_ne_bytes()),
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_raw_lerc_blob(
    blob: &[u8],
    out: &mut [u8],
    dt: LercDataType,
    n_depth: c_int,
    n_cols: c_int,
    n_rows: c_int,
    expected_bytes: usize,
    allow_alpha_opt: bool,
    tracker: &mut AllocTracker,
) -> TiffResult<usize> {
    let blob_len_u32 =
        c_uint::try_from(blob.len()).map_err(|_| lerc_err("LERC blob size exceeds u32"))?;
    let mut info = [0_u32; LERC_INFO_LEN];
    // SAFETY: `blob` is readable for `blob.len()` bytes and `info` has `LERC_INFO_LEN` elements.
    let info_status = unsafe {
        lerc_getBlobInfo(
            blob.as_ptr(),
            blob_len_u32,
            info.as_mut_ptr(),
            ptr::null_mut(),
            LERC_INFO_LEN as c_int,
            0,
        )
    };
    map_lerc_status("lerc_getBlobInfo", info_status)?;

    let blob_dim = info[INFO_NDIM] as usize;
    let blob_bands = info[INFO_NBANDS] as usize;
    let blob_masks = info[INFO_NMASKS] as usize;
    let blob_size = info[INFO_BLOB_SIZE] as usize;
    let depth_usize = n_depth as usize;

    let masks_valid = blob_masks == 0 || blob_masks == 1 || (blob_bands > 0 && blob_masks == blob_bands);
    let layout = if blob_dim == depth_usize && blob_bands == 1 && blob_masks <= 1 {
        Some(DecodeLayout::Direct)
    } else if blob_dim == 1 && blob_bands == depth_usize && depth_usize > 1 && masks_valid {
        Some(DecodeLayout::PlanarBands)
    } else if allow_alpha_opt
        && dt == LercDataType::UChar
        && depth_usize > 1
        && blob_dim == depth_usize - 1
        && blob_bands == 1
        && blob_masks <= 1
    {
        Some(DecodeLayout::AlphaMaskOpt)
    } else {
        None
    };

    if info[INFO_VERSION] == 0
        || info[INFO_DATA_TYPE] != dt as u32
        || info[INFO_NDEPTH] != info[INFO_NDIM]
        || info[INFO_NCOLS] != n_cols as u32
        || info[INFO_NROWS] != n_rows as u32
        || info[INFO_NUSES_NODATA] != 0
        || blob_size == 0
        || blob_size != blob.len()
        || !masks_valid
        || layout.is_none()
    {
        return Err(lerc_err(format!(
            "LERC blob header mismatch: ver={}, dt={}, nDim={}, nDepth={}, cols={}, rows={}, bands={}, masks={}, usesNoData={}, blobSz={} (expected dt={}, depth={}, {}x{}, len={})",
            info[INFO_VERSION],
            info[INFO_DATA_TYPE],
            info[INFO_NDIM],
            info[INFO_NDEPTH],
            info[INFO_NCOLS],
            info[INFO_NROWS],
            info[INFO_NBANDS],
            info[INFO_NMASKS],
            info[INFO_NUSES_NODATA],
            info[INFO_BLOB_SIZE],
            dt as u32,
            n_depth,
            n_cols,
            n_rows,
            blob.len()
        )));
    }
    let layout = layout.expect("checked layout is_some");

    let nb_pixels = (n_cols as usize) * (n_rows as usize);
    let mut scratch = DecodeScratch::default();

    if blob_masks > 0 {
        let mask_len = nb_pixels
            .checked_mul(blob_masks)
            .ok_or_else(|| lerc_err("LERC mask byte size overflow"))?;
        scratch.mask_buf = Some(alloc_tracked_u8(mask_len, tracker)?);
    }

    let (dec_depth, dec_bands, dst_ptr): (c_int, c_int, *mut c_void) = match layout {
        DecodeLayout::Direct => {
            let align = dt.elem_size();
            let ptr = if !(out.as_mut_ptr() as usize).is_multiple_of(align) {
                let buf = match alloc_aligned_u64(expected_bytes, tracker) {
                    Ok(v) => v,
                    Err(e) => {
                        scratch.release(tracker);
                        return Err(e);
                    }
                };
                scratch.aligned_buf = Some(buf);
                scratch.aligned_buf.as_mut().expect("just set").0.as_mut_ptr().cast::<c_void>()
            } else {
                out.as_mut_ptr().cast::<c_void>()
            };
            (n_depth, 1, ptr)
        }
        DecodeLayout::PlanarBands => {
            let buf = match alloc_aligned_u64(expected_bytes, tracker) {
                Ok(v) => v,
                Err(e) => {
                    scratch.release(tracker);
                    return Err(e);
                }
            };
            scratch.planar_buf = Some(buf);
            let ptr = scratch.planar_buf.as_mut().expect("just set").0.as_mut_ptr().cast::<c_void>();
            (1, blob_bands as c_int, ptr)
        }
        DecodeLayout::AlphaMaskOpt => {
            let color_bytes = nb_pixels * (depth_usize - 1);
            let buf = match alloc_tracked_u8(color_bytes, tracker) {
                Ok(v) => v,
                Err(e) => {
                    scratch.release(tracker);
                    return Err(e);
                }
            };
            scratch.color_buf = Some(buf);
            let ptr = scratch.color_buf.as_mut().expect("just set").0.as_mut_ptr().cast::<c_void>();
            ((depth_usize - 1) as c_int, 1, ptr)
        }
    };

    let mask_ptr = match scratch.mask_buf.as_mut() {
        Some((m, _)) => m.as_mut_ptr(),
        None => ptr::null_mut(),
    };

    // SAFETY: `blob` is validated by `lerc_getBlobInfo`, `mask_ptr` is either null or covers
    // `nb_pixels * blob_masks` bytes, and `dst_ptr` is properly aligned and sized for `(dec_depth, n_cols, n_rows, dec_bands, dt)`.
    let dec_status = unsafe {
        lerc_decode(
            blob.as_ptr(),
            blob_len_u32,
            blob_masks as c_int,
            mask_ptr,
            dec_depth,
            n_cols,
            n_rows,
            dec_bands,
            dt as c_uint,
            dst_ptr,
        )
    };
    let dec_res = map_lerc_status("lerc_decode", dec_status);

    if dec_res.is_ok() {
        let elem_sz = dt.elem_size();
        match layout {
            DecodeLayout::Direct => {
                if let Some((buf, _)) = scratch.aligned_buf.as_ref() {
                    // SAFETY: `buf` holds at least `expected_bytes` initialized bytes after `lerc_decode`.
                    let src = unsafe {
                        std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), expected_bytes)
                    };
                    out[..expected_bytes].copy_from_slice(src);
                }
                if blob_masks > 0 && dt.is_float() {
                    let mask = &scratch.mask_buf.as_ref().expect("mask present").0;
                    let pix_bytes = depth_usize * elem_sz;
                    for (p, pix) in out[..expected_bytes].chunks_exact_mut(pix_bytes).enumerate() {
                        if mask[p] == 0 {
                            for sample in pix.chunks_exact_mut(elem_sz) {
                                write_quiet_nan(sample, dt);
                            }
                        }
                    }
                }
            }
            DecodeLayout::PlanarBands => {
                let planar_u64 = &scratch.planar_buf.as_ref().expect("planar present").0;
                // SAFETY: `planar_u64` holds `expected_bytes` initialized planar bytes.
                let planar_bytes = unsafe {
                    std::slice::from_raw_parts(planar_u64.as_ptr().cast::<u8>(), expected_bytes)
                };
                let mask_opt = scratch.mask_buf.as_ref().map(|(m, _)| m.as_slice());
                let pix_bytes = depth_usize * elem_sz;
                for b in 0..depth_usize {
                    for p in 0..nb_pixels {
                        let invalid = mask_opt.is_some_and(|m| {
                            let idx = if blob_masks == 1 { p } else { b * nb_pixels + p };
                            m[idx] == 0
                        });
                        let dst_off = p * pix_bytes + b * elem_sz;
                        if invalid && dt.is_float() {
                            write_quiet_nan(&mut out[dst_off..dst_off + elem_sz], dt);
                        } else {
                            let src_off = (b * nb_pixels + p) * elem_sz;
                            out[dst_off..dst_off + elem_sz]
                                .copy_from_slice(&planar_bytes[src_off..src_off + elem_sz]);
                        }
                    }
                }
            }
            DecodeLayout::AlphaMaskOpt => {
                let color = &scratch.color_buf.as_ref().expect("color present").0;
                let mask_opt = scratch.mask_buf.as_ref().map(|(m, _)| m.as_slice());
                let color_ch = depth_usize - 1;
                for (p, dst) in out[..expected_bytes]
                    .chunks_exact_mut(depth_usize)
                    .enumerate()
                {
                    let valid = mask_opt.is_none_or(|m| m[p] != 0);
                    if valid {
                        dst[..color_ch]
                            .copy_from_slice(&color[p * color_ch..(p + 1) * color_ch]);
                        dst[color_ch] = 255;
                    } else {
                        dst.fill(0);
                    }
                }
            }
        }
    }

    scratch.release(tracker);
    dec_res.map(|()| expected_bytes)
}

#[allow(clippy::too_many_arguments)]
fn decode_lerc_inner(
    input: &[u8],
    out: &mut [u8],
    chunk: &ChunkInfo,
    cfg: &LercConfig,
    add_compression_explicit: bool,
    allow_alpha_opt: bool,
    runtime: &mut LercRuntime,
    tracker: &mut AllocTracker,
) -> TiffResult<usize> {
    let (dt, n_depth, n_cols, n_rows, expected_bytes) = validate_chunk_layout(chunk)?;
    if out.len() < expected_bytes {
        return Err(lerc_err(format!(
            "LERC output buffer too small: need {expected_bytes} bytes, got {}",
            out.len()
        )));
    }
    if input.is_empty() {
        return Err(lerc_err("Empty LERC payload"));
    }

    let guard = effective_bomb_guard(cfg, tracker);
    guard.check_output(input.len(), expected_bytes as u64)?;
    tracker.check_limit(expected_bytes, LERC_MODULE)?;

    let effective_add = if add_compression_explicit {
        cfg.add_compression
    } else {
        detect_add_compression(input)
    };

    if effective_add as i32 == LERC_ADD_COMPRESSION_NONE {
        return decode_raw_lerc_blob(
            input,
            out,
            dt,
            n_depth,
            n_cols,
            n_rows,
            expected_bytes,
            allow_alpha_opt,
            tracker,
        );
    }

    let nb_pixels = (n_cols as usize) * (n_rows as usize);
    let mask_cap_bytes = if dt.is_float() {
        nb_pixels.saturating_mul(n_depth as usize)
    } else {
        nb_pixels
    };
    let lerc_blob_cap =
        compute_lerc_blob_cap(expected_bytes, mask_cap_bytes, input.len(), &guard, tracker);

    let mut blob_guard = BlobBufGuard::new(&mut runtime.blob_buf, tracker);
    let blob_len = match effective_add as i32 {
        LERC_ADD_COMPRESSION_DEFLATE => {
            blob_guard.reserve_for_use(lerc_blob_cap)?;
            blob_guard.buf.resize(lerc_blob_cap, 0);
            let dec = match &mut runtime.deflate_dec {
                Some(d) => d,
                None => runtime
                    .deflate_dec
                    .insert(InflateDecoder::new().map_err(map_zlib_err)?),
            };
            dec.decompress_bounded(input, &mut blob_guard.buf[..lerc_blob_cap], cfg.max_ratio)
                .map_err(map_zlib_err)?
        }
        _ => decompress_zstd_into_guard(
            &mut runtime.zstd_dctx,
            input,
            lerc_blob_cap,
            &guard,
            &mut blob_guard,
        )?,
    };

    decode_raw_lerc_blob(
        &blob_guard.buf[..blob_len],
        out,
        dt,
        n_depth,
        n_cols,
        n_rows,
        expected_bytes,
        allow_alpha_opt,
        blob_guard.tracker,
    )
}

/// Decodes a LERC payload `input` directly into `out`, validating `lerc_getBlobInfo` metadata
/// against `chunk` and enforcing [`CompressionBombGuard`] and [`AllocTracker`] bounds.
pub fn decode_lerc(
    input: &[u8],
    out: &mut [u8],
    chunk: &ChunkInfo,
    cfg: &LercConfig,
    tracker: &mut AllocTracker,
) -> TiffResult<usize> {
    cfg.validate()?;
    let mut runtime = LercRuntime::default();
    decode_lerc_inner(input, out, chunk, cfg, true, true, &mut runtime, tracker)
}

/// [`CompressionCodec`] implementation for `COMPRESSION_LERC` (`34887`).
pub struct LercCodec {
    config: LercConfig,
    has_lerc_parameters: bool,
    add_compression_explicit: bool,
    has_dir_info: bool,
    dir_samples_per_pixel: u16,
    dir_photometric: u16,
    dir_extra_samples: Vec<u16>,
    runtime: LercRuntime,
}

impl fmt::Debug for LercCodec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LercCodec")
            .field("config", &self.config)
            .field("has_lerc_parameters", &self.has_lerc_parameters)
            .field("add_compression_explicit", &self.add_compression_explicit)
            .field("dir_samples_per_pixel", &self.dir_samples_per_pixel)
            .field("dir_photometric", &self.dir_photometric)
            .field("dir_extra_samples", &self.dir_extra_samples)
            .finish()
    }
}

impl Clone for LercCodec {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            has_lerc_parameters: self.has_lerc_parameters,
            add_compression_explicit: self.add_compression_explicit,
            has_dir_info: self.has_dir_info,
            dir_samples_per_pixel: self.dir_samples_per_pixel,
            dir_photometric: self.dir_photometric,
            dir_extra_samples: self.dir_extra_samples.clone(),
            runtime: LercRuntime::default(),
        }
    }
}

impl Default for LercCodec {
    fn default() -> Self {
        Self::new()
    }
}

impl LercCodec {
    /// Creates a new [`LercCodec`] with default lossless settings (`version = 4`,
    /// `add_compression = 0`, `max_z_error = 0.0`).
    pub const fn new() -> Self {
        Self {
            config: LercConfig::new(),
            has_lerc_parameters: false,
            add_compression_explicit: false,
            has_dir_info: false,
            dir_samples_per_pixel: 1,
            dir_photometric: PHOTOMETRIC_MINISBLACK,
            dir_extra_samples: Vec::new(),
            runtime: LercRuntime {
                deflate_enc: None,
                deflate_dec: None,
                zstd_cctx: None,
                zstd_dctx: None,
                blob_buf: Vec::new(),
            },
        }
    }

    /// Creates a [`LercCodec`] from an explicit [`LercConfig`].
    pub const fn with_config(config: LercConfig) -> Self {
        Self {
            config,
            has_lerc_parameters: true,
            add_compression_explicit: true,
            has_dir_info: false,
            dir_samples_per_pixel: 1,
            dir_photometric: PHOTOMETRIC_MINISBLACK,
            dir_extra_samples: Vec::new(),
            runtime: LercRuntime {
                deflate_enc: None,
                deflate_dec: None,
                zstd_cctx: None,
                zstd_dctx: None,
                blob_buf: Vec::new(),
            },
        }
    }

    /// Returns a shared reference to the underlying [`LercConfig`].
    pub const fn config(&self) -> &LercConfig {
        &self.config
    }

    fn cache_dir_info(&mut self, dir: &CodecDirSnapshot) {
        self.has_dir_info = true;
        self.dir_samples_per_pixel = dir.samples_per_pixel;
        self.dir_photometric = dir.photometric;
        self.dir_extra_samples.clone_from(&dir.extra_samples);
    }

    fn allow_alpha_mask_opt(&self, chunk: &ChunkInfo) -> bool {
        if !self.has_dir_info {
            return false;
        }
        chunk.planar_config == PLANARCONFIG_CONTIG
            && chunk.samples_per_pixel == self.dir_samples_per_pixel
            && chunk.samples_per_pixel > 1
            && self.dir_extra_samples.as_slice() == [EXTRASAMPLE_UNASSALPHA]
    }

    /// Returns linked directory tag updates triggered after setting `tag`.
    #[allow(dead_code)] // Wave 4E wires trait hook into `tiff-io`/`pipeline`.
    pub(crate) fn linked_dir_fields(&self, tag: u32, _dir: &CodecDirSnapshot) -> Vec<(u32, TagValue)> {
        if matches!(tag, TIFFTAG_LERC_VERSION | TIFFTAG_LERC_ADD_COMPRESSION) {
            vec![(
                TIFFTAG_LERC_PARAMETERS,
                TagValue::Long(vec![self.config.version, self.config.add_compression]),
            )]
        } else {
            Vec::new()
        }
    }

    /// Returns directory fields persisted prior to pre-write tag fixups.
    #[allow(dead_code)] // Wave 4E wires trait hook into `tiff-io`/`pipeline`.
    pub(crate) fn pre_write_dir_fields(&self, _dir: &CodecDirSnapshot) -> Vec<(u32, TagValue)> {
        vec![(
            TIFFTAG_LERC_PARAMETERS,
            TagValue::Long(vec![self.config.version, self.config.add_compression]),
        )]
    }

    /// Returns the codec maximum expected compression ratio (`0` = unspecified, matching `tif_lerc.c`).
    #[allow(dead_code)] // Wave 4E wires trait hook into `tiff-io`/`pipeline`.
    pub(crate) fn max_compression_ratio(&self, _dir: &CodecDirSnapshot) -> u64 {
        0
    }
}

impl CompressionCodec for LercCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_LERC
    }

    fn name(&self) -> &str {
        "LERC"
    }

    fn set_max_ratio(&mut self, max_ratio: u64) {
        self.config.max_ratio = max_ratio;
    }

    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        codec_fields_for_scheme(COMPRESSION_LERC)
    }

    fn setup_decode(
        &mut self,
        dir: &CodecDirSnapshot,
        _io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        validate_dir_layout(dir)?;
        self.cache_dir_info(dir);
        Ok(())
    }

    fn setup_encode(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        validate_dir_layout(dir)?;
        self.cache_dir_info(dir);
        Ok(())
    }

    fn pre_decode(&mut self, _sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        validate_dir_layout(dir)?;
        self.cache_dir_info(dir);
        Ok(())
    }

    fn pre_encode(&mut self, _sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        validate_dir_layout(dir)?;
        self.cache_dir_info(dir);
        Ok(())
    }

    fn vset_field(&mut self, tag: u32, val: CodecFieldVal) -> TiffResult<bool> {
        let handled = self.config.vset_field(tag, &val)?;
        if handled {
            match tag {
                TIFFTAG_LERC_PARAMETERS | TIFFTAG_LERC_ADD_COMPRESSION => {
                    self.has_lerc_parameters = true;
                    self.add_compression_explicit = true;
                }
                TIFFTAG_LERC_VERSION => {
                    self.has_lerc_parameters = true;
                }
                _ => {}
            }
        }
        Ok(handled)
    }

    fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        self.config.vget_field(tag)
    }

    fn cleanup(&mut self) {
        let max_ratio = self.config.max_ratio;
        let max_decoded_bytes = self.config.max_decoded_bytes;
        self.config = LercConfig::new()
            .with_max_ratio(max_ratio)
            .with_max_decoded_bytes(max_decoded_bytes);
        self.has_lerc_parameters = false;
        self.add_compression_explicit = false;
        self.has_dir_info = false;
        self.dir_samples_per_pixel = 1;
        self.dir_photometric = PHOTOMETRIC_MINISBLACK;
        self.dir_extra_samples.clear();
        self.runtime = LercRuntime::default();
    }

    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        self.config.validate()?;
        check_out_capacity(
            COMPRESSION_LERC,
            self.name(),
            out.len(),
            chunk.expected_decoded_bytes,
        )?;
        let (_, _, _, _, expected_bytes) = validate_chunk_layout(chunk)?;
        if chunk.expected_decoded_bytes > 0 && chunk.expected_decoded_bytes != expected_bytes {
            return Err(lerc_err(format!(
                "LERC expected_decoded_bytes mismatch: got {}, expected {expected_bytes}",
                chunk.expected_decoded_bytes
            )));
        }
        let allow_alpha_opt = !self.has_dir_info || self.allow_alpha_mask_opt(chunk);
        let add_explicit = self.add_compression_explicit;
        let cfg = &self.config;
        let runtime = &mut self.runtime;
        decode_lerc_inner(
            input,
            out,
            chunk,
            cfg,
            add_explicit,
            allow_alpha_opt,
            runtime,
            tracker,
        )
    }

    fn encode_chunk(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        let allow_alpha_opt = self.allow_alpha_mask_opt(chunk);
        let cfg = &self.config;
        let runtime = &mut self.runtime;
        encode_lerc_inner(input, out, chunk, cfg, allow_alpha_opt, runtime, tracker)
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}
