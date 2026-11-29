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
 * IN NO EVENT SHALL SAM LEFFLER OR SILICON GRAPHICS BE LIABLE FOR
 * ANY SPECIAL, INCIDENTAL, INDIRECT OR CONSEQUENTIAL DAMAGES OF ANY KIND,
 * OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
 * WHETHER OR NOT ADVISED OF THE POSSIBILITY OF DAMAGE, AND ON ANY THEORY OF
 * LIABILITY, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE
 * OF THIS SOFTWARE.
 */

//! Zstandard (`COMPRESSION_ZSTD` = 50000) codec backed by system `libzstd`.
//!
//! Reuses `ZSTD_CCtx` and `ZSTD_DCtx` across strips/tiles via RAII `Drop`
//! guards and bounds decompression windows using `ZSTD_d_windowLogMax` derived
//! from [`AllocTracker`] / `OpenOptions` memory limits.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::mem::{align_of, offset_of, size_of, MaybeUninit};
use std::ptr::NonNull;

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::{
    COMPRESSION_ZSTD, SAMPLEFORMAT_IEEEFP, TIFFTAG_PREDICTOR, TIFFTAG_ZSTD_LEVEL,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, CodecIoContext};
use tiff_io::field::{codec_fields_for_scheme, FieldDescriptor};

use crate::codec::{check_out_capacity, ChunkInfo, CompressionBombGuard, CompressionCodec};
use crate::deflate::{clamp_output_limit, encode_to_spare};
use crate::predictor::PredictorKind;

/// Default `TIFFTAG_ZSTD_LEVEL` matching upstream `tif_zstd.c`.
const DEFAULT_ZSTD_LEVEL: i32 = 9;
/// Default safe `ZSTD_d_windowLogMax` (128 MiB) when `AllocTracker` has no explicit cap.
const DEFAULT_WINDOW_LOG_MAX: u32 = 27;
/// Default compression bomb ratio limit (accommodates legitimate uniform strips under Zstd RLE blocks).
const DEFAULT_MAX_BOMB_RATIO: u64 = 100_000;
/// Upstream LibTIFF `TIFFGetMaxCompressionRatio` value for ZSTD (`0`, unbounded).
const TIFF_ZSTD_MAX_COMPRESSION_RATIO: u64 = 0;

pub(crate) mod ffi {
    use std::ffi::{c_char, c_int, c_uint, c_void};
    use std::marker::{PhantomData, PhantomPinned};

    /// Opaque handle representing `ZSTD_CCtx`.
    #[repr(C)]
    pub(crate) struct ZstdCCtx {
        _data: [u8; 0],
        _marker: PhantomData<(*mut u8, PhantomPinned)>,
    }

    /// Opaque handle representing `ZSTD_DCtx`.
    #[repr(C)]
    pub(crate) struct ZstdDCtx {
        _data: [u8; 0],
        _marker: PhantomData<(*mut u8, PhantomPinned)>,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub(crate) struct ZstdInBuffer {
        pub(crate) src: *const c_void,
        pub(crate) size: usize,
        pub(crate) pos: usize,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub(crate) struct ZstdOutBuffer {
        pub(crate) dst: *mut c_void,
        pub(crate) size: usize,
        pub(crate) pos: usize,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub(crate) struct ZstdBounds {
        pub(crate) _error: usize,
        pub(crate) lower_bound: c_int,
        pub(crate) upper_bound: c_int,
    }

    pub(crate) const ZSTD_C_COMPRESSION_LEVEL: c_int = 100;
    pub(crate) const ZSTD_D_WINDOW_LOG_MAX: c_int = 100;
    pub(crate) const ZSTD_RESET_SESSION_ONLY: c_int = 1;

    pub(crate) const ZSTD_CONTENTSIZE_UNKNOWN: u64 = u64::MAX;
    pub(crate) const ZSTD_CONTENTSIZE_ERROR: u64 = u64::MAX - 1;
    pub(crate) const ZSTD_ERROR_FRAME_PARAMETER_WINDOW_TOO_LARGE: c_int = 16;

    extern "C" {
        pub(crate) fn ZSTD_versionNumber() -> c_uint;
        pub(crate) fn ZSTD_isError(code: usize) -> c_uint;
        pub(crate) fn ZSTD_getErrorName(code: usize) -> *const c_char;
        pub(crate) fn ZSTD_getErrorCode(function_result: usize) -> c_int;
        pub(crate) fn ZSTD_compressBound(src_size: usize) -> usize;
        pub(crate) fn ZSTD_compress(
            dst: *mut c_void,
            dst_capacity: usize,
            src: *const c_void,
            src_size: usize,
            compression_level: c_int,
        ) -> usize;
        pub(crate) fn ZSTD_minCLevel() -> c_int;
        pub(crate) fn ZSTD_maxCLevel() -> c_int;

        pub(crate) fn ZSTD_createCCtx() -> *mut ZstdCCtx;
        pub(crate) fn ZSTD_freeCCtx(cctx: *mut ZstdCCtx) -> usize;
        pub(crate) fn ZSTD_CCtx_setParameter(
            cctx: *mut ZstdCCtx,
            param: c_int,
            value: c_int,
        ) -> usize;
        pub(crate) fn ZSTD_compress2(
            cctx: *mut ZstdCCtx,
            dst: *mut c_void,
            dst_capacity: usize,
            src: *const c_void,
            src_size: usize,
        ) -> usize;
        #[cfg(test)]
        pub(crate) fn ZSTD_compressStream(
            zcs: *mut ZstdCCtx,
            output: *mut ZstdOutBuffer,
            input: *mut ZstdInBuffer,
        ) -> usize;
        #[cfg(test)]
        pub(crate) fn ZSTD_endStream(zcs: *mut ZstdCCtx, output: *mut ZstdOutBuffer) -> usize;

        pub(crate) fn ZSTD_createDCtx() -> *mut ZstdDCtx;
        pub(crate) fn ZSTD_freeDCtx(dctx: *mut ZstdDCtx) -> usize;
        pub(crate) fn ZSTD_DCtx_reset(dctx: *mut ZstdDCtx, reset: c_int) -> usize;
        pub(crate) fn ZSTD_DCtx_setParameter(
            dctx: *mut ZstdDCtx,
            param: c_int,
            value: c_int,
        ) -> usize;
        pub(crate) fn ZSTD_dParam_getBounds(d_param: c_int) -> ZstdBounds;
        pub(crate) fn ZSTD_getFrameContentSize(src: *const c_void, src_size: usize) -> u64;
        pub(crate) fn ZSTD_decompressStream(
            zds: *mut ZstdDCtx,
            output: *mut ZstdOutBuffer,
            input: *mut ZstdInBuffer,
        ) -> usize;
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<ffi::ZstdInBuffer>() == 24);
    assert!(align_of::<ffi::ZstdInBuffer>() == 8);
    assert!(offset_of!(ffi::ZstdInBuffer, src) == 0);
    assert!(offset_of!(ffi::ZstdInBuffer, size) == 8);
    assert!(offset_of!(ffi::ZstdInBuffer, pos) == 16);

    assert!(size_of::<ffi::ZstdOutBuffer>() == 24);
    assert!(align_of::<ffi::ZstdOutBuffer>() == 8);
    assert!(offset_of!(ffi::ZstdOutBuffer, dst) == 0);
    assert!(offset_of!(ffi::ZstdOutBuffer, size) == 8);
    assert!(offset_of!(ffi::ZstdOutBuffer, pos) == 16);
};

fn zstd_error_name(code: usize) -> String {
    // SAFETY: `ZSTD_getErrorName` always returns a valid static NUL-terminated C string.
    let ptr: *const c_char = unsafe { ffi::ZSTD_getErrorName(code) };
    // SAFETY: `ZSTD_getErrorName` guarantees a non-null static C string.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn check_zstd_code(code: usize, op: &str) -> TiffResult<usize> {
    // SAFETY: `ZSTD_isError` inspects the return code value without dereferencing pointers.
    if unsafe { ffi::ZSTD_isError(code) } != 0 {
        return Err(TiffError::Codec {
            scheme: COMPRESSION_ZSTD,
            message: format!("{op}: {}", zstd_error_name(code)),
        });
    }
    Ok(code)
}

pub(crate) fn non_null_handle<T>(raw: *mut T, op: &str) -> TiffResult<NonNull<T>> {
    NonNull::new(raw).ok_or_else(|| TiffError::Codec {
        scheme: COMPRESSION_ZSTD,
        message: format!("{op} returned NULL"),
    })
}

/// RAII owner for an allocated `ZSTD_CCtx`.
#[derive(Debug)]
pub(crate) struct ZstdCCtxGuard {
    pub(crate) ptr: NonNull<ffi::ZstdCCtx>,
    configured_level: Option<i32>,
}

// SAFETY: A `ZSTD_CCtx` is self-contained per-stream compression state with no thread affinity,
// and `ZstdCCtxGuard` uniquely owns it.
unsafe impl Send for ZstdCCtxGuard {}

impl ZstdCCtxGuard {
    pub(crate) fn new() -> TiffResult<Self> {
        // SAFETY: `ZSTD_createCCtx` allocates and initializes a new context or returns NULL.
        let ptr = non_null_handle(unsafe { ffi::ZSTD_createCCtx() }, "ZSTD_createCCtx()")?;
        Ok(Self {
            ptr,
            configured_level: None,
        })
    }

    pub(crate) fn set_param(&mut self, param: c_int, value: i32) -> TiffResult<()> {
        // SAFETY: `self.ptr` is uniquely owned and `ZSTD_CCtx_setParameter` validates `param`.
        let rc = unsafe { ffi::ZSTD_CCtx_setParameter(self.ptr.as_ptr(), param, value as c_int) };
        check_zstd_code(rc, "ZSTD_CCtx_setParameter")?;
        Ok(())
    }

    pub(crate) fn set_level(&mut self, level: i32) -> TiffResult<()> {
        if self.configured_level != Some(level) {
            self.set_param(ffi::ZSTD_C_COMPRESSION_LEVEL, level)?;
            self.configured_level = Some(level);
        }
        Ok(())
    }

    fn compress_raw(
        &mut self,
        input: &[u8],
        out_ptr: *mut c_void,
        out_len: usize,
    ) -> TiffResult<usize> {
        // SAFETY: `self.ptr` is uniquely owned; `input` and `out_ptr..out_ptr + out_len` are
        // valid disjoint regions.
        let rc = unsafe {
            ffi::ZSTD_compress2(
                self.ptr.as_ptr(),
                out_ptr,
                out_len,
                input.as_ptr().cast::<c_void>(),
                input.len(),
            )
        };
        check_zstd_code(rc, "ZSTD_compress2")
    }

    #[allow(dead_code)]
    pub(crate) fn compress_into(&mut self, input: &[u8], out: &mut [u8]) -> TiffResult<usize> {
        self.compress_raw(input, out.as_mut_ptr().cast::<c_void>(), out.len())
    }

    pub(crate) fn compress_into_uninit(
        &mut self,
        input: &[u8],
        out: &mut [MaybeUninit<u8>],
    ) -> TiffResult<usize> {
        self.compress_raw(input, out.as_mut_ptr().cast::<c_void>(), out.len())
    }
}

impl Drop for ZstdCCtxGuard {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was created by `ZSTD_createCCtx` and is freed once.
        unsafe {
            let _ = ffi::ZSTD_freeCCtx(self.ptr.as_ptr());
        }
    }
}

/// RAII owner for an allocated `ZSTD_DCtx`.
#[derive(Debug)]
pub(crate) struct ZstdDCtxGuard {
    ptr: NonNull<ffi::ZstdDCtx>,
    window_log_max: Option<i32>,
}

// SAFETY: A `ZSTD_DCtx` is self-contained decompression state with no thread affinity, and
// `ZstdDCtxGuard` uniquely owns it.
unsafe impl Send for ZstdDCtxGuard {}

impl ZstdDCtxGuard {
    pub(crate) fn new() -> TiffResult<Self> {
        // SAFETY: `ZSTD_createDCtx` allocates and initializes a new context or returns NULL.
        let ptr = non_null_handle(unsafe { ffi::ZSTD_createDCtx() }, "ZSTD_createDCtx()")?;
        Ok(Self {
            ptr,
            window_log_max: None,
        })
    }

    pub(crate) fn prepare(&mut self, window_log_max: i32) -> TiffResult<()> {
        // SAFETY: `self.ptr` is uniquely owned; resetting session preserves sticky parameters.
        unsafe {
            let _ = ffi::ZSTD_DCtx_reset(self.ptr.as_ptr(), ffi::ZSTD_RESET_SESSION_ONLY);
        }
        if self.window_log_max != Some(window_log_max) {
            // SAFETY: `self.ptr` is uniquely owned and `window_log_max` is clamped to `dParam` bounds.
            let prc = unsafe {
                ffi::ZSTD_DCtx_setParameter(
                    self.ptr.as_ptr(),
                    ffi::ZSTD_D_WINDOW_LOG_MAX,
                    window_log_max as c_int,
                )
            };
            check_zstd_code(prc, "ZSTD_DCtx_setParameter(windowLogMax)")?;
            self.window_log_max = Some(window_log_max);
        }
        Ok(())
    }

    pub(crate) fn decompress_step(
        &mut self,
        in_buf: &mut ffi::ZstdInBuffer,
        out_buf: &mut ffi::ZstdOutBuffer,
    ) -> Result<usize, usize> {
        // SAFETY: `self.ptr` is uniquely owned; `in_buf` and `out_buf` describe disjoint valid
        // buffers owned by the caller for the duration of this call.
        let rc = unsafe { ffi::ZSTD_decompressStream(self.ptr.as_ptr(), out_buf, in_buf) };
        // SAFETY: `ZSTD_isError` inspects the return code value only.
        if unsafe { ffi::ZSTD_isError(rc) } != 0 {
            Err(rc)
        } else {
            Ok(rc)
        }
    }
}

impl Drop for ZstdDCtxGuard {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was created by `ZSTD_createDCtx` and is freed once.
        unsafe {
            let _ = ffi::ZSTD_freeDCtx(self.ptr.as_ptr());
        }
    }
}

/// TIFF Zstandard (`COMPRESSION_ZSTD` = 50000) compression and decompression codec.
#[derive(Debug)]
pub struct ZstdCodec {
    level: i32,
    predictor: Option<u16>,
    max_ratio: u64,
    cctx: Option<ZstdCCtxGuard>,
    dctx: Option<ZstdDCtxGuard>,
}

impl Clone for ZstdCodec {
    fn clone(&self) -> Self {
        Self {
            level: self.level,
            predictor: self.predictor,
            max_ratio: self.max_ratio,
            cctx: None,
            dctx: None,
        }
    }
}

impl Default for ZstdCodec {
    fn default() -> Self {
        Self::new()
    }
}

impl ZstdCodec {
    /// Creates a new `ZstdCodec` with upstream LibTIFF's default level (`9`).
    pub fn new() -> Self {
        Self {
            level: DEFAULT_ZSTD_LEVEL,
            predictor: None,
            max_ratio: DEFAULT_MAX_BOMB_RATIO,
            cctx: None,
            dctx: None,
        }
    }

    /// Returns the runtime `libzstd` version number (`ZSTD_versionNumber()`).
    pub fn library_version() -> u32 {
        // SAFETY: `ZSTD_versionNumber` takes no parameters and returns a constant version integer.
        unsafe { ffi::ZSTD_versionNumber() }
    }

    /// Returns the inclusive `(min, max)` compression level range supported by `libzstd`.
    pub fn level_bounds() -> (i32, i32) {
        // SAFETY: `ZSTD_minCLevel` and `ZSTD_maxCLevel` take no arguments and return static bounds.
        unsafe { (ffi::ZSTD_minCLevel(), ffi::ZSTD_maxCLevel()) }
    }

    /// Returns the currently configured `TIFFTAG_ZSTD_LEVEL`.
    pub fn compression_level(&self) -> i32 {
        self.level
    }

    /// Returns the upstream `TIFFGetMaxCompressionRatio` bound for ZSTD (`0`, unbounded).
    #[allow(dead_code)]
    pub(crate) fn max_compression_ratio(&self, _dir: &CodecDirSnapshot) -> u64 {
        TIFF_ZSTD_MAX_COMPRESSION_RATIO
    }

    fn window_log_bounds() -> (i32, i32) {
        // SAFETY: `ZSTD_dParam_getBounds` inspects a constant parameter enum value only.
        let bounds = unsafe { ffi::ZSTD_dParam_getBounds(ffi::ZSTD_D_WINDOW_LOG_MAX) };
        (bounds.lower_bound, bounds.upper_bound)
    }

    pub(crate) fn alloc_limit_error(tracker: &AllocTracker, requested: usize) -> TiffError {
        let max_single = tracker.max_single();
        let max_cum = tracker.max_cumulated();
        if max_single > 0 && requested > max_single {
            TiffError::single_alloc_limit("ZstdCodec::decode_chunk", requested, max_single)
        } else {
            TiffError::AllocationLimitExceeded {
                module: std::borrow::Cow::Borrowed("ZstdCodec::decode_chunk"),
                requested,
                current: tracker.current_cumulated(),
                limit: max_cum,
                cumulated: true,
            }
        }
    }

    pub(crate) fn compute_window_log_max(tracker: &AllocTracker) -> TiffResult<(i32, bool)> {
        let (min_log, max_log) = Self::window_log_bounds();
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
            return Err(Self::alloc_limit_error(tracker, min_bytes));
        }

        let log2 = budget.ilog2() as i32;
        Ok((log2.clamp(min_log, max_log), true))
    }

    fn validate_dir_predictor(&self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        let kind = PredictorKind::from_u16(dir.predictor)?;
        let supported = match kind {
            PredictorKind::None => true,
            PredictorKind::Horizontal => matches!(dir.bits_per_sample, 8 | 16 | 32 | 64),
            PredictorKind::FloatingPoint => {
                dir.sample_format == SAMPLEFORMAT_IEEEFP
                    && matches!(dir.bits_per_sample, 16 | 24 | 32 | 64)
            }
        };
        if !supported {
            return Err(TiffError::Unsupported(format!(
                "{} does not support predictor {:?} with sample_format={} bits_per_sample={}",
                self.name(),
                kind,
                dir.sample_format,
                dir.bits_per_sample
            )));
        }
        Ok(())
    }

    fn map_decompress_err(
        code: usize,
        limited_by_tracker: bool,
        window_log_max: i32,
        tracker: &AllocTracker,
    ) -> TiffError {
        // SAFETY: `ZSTD_getErrorCode` inspects an integer code only.
        let err_code = unsafe { ffi::ZSTD_getErrorCode(code) };
        if err_code == ffi::ZSTD_ERROR_FRAME_PARAMETER_WINDOW_TOO_LARGE && limited_by_tracker {
            let min_excess = 1usize
                .checked_shl((window_log_max as u32).saturating_add(1))
                .unwrap_or(usize::MAX);
            Self::alloc_limit_error(tracker, min_excess)
        } else {
            TiffError::Codec {
                scheme: COMPRESSION_ZSTD,
                message: format!("ZSTD_decompressStream: {}", zstd_error_name(code)),
            }
        }
    }

    fn codec_val_as_i32(tag: u32, val: CodecFieldVal) -> TiffResult<i32> {
        match val {
            CodecFieldVal::I32(v) => Ok(v),
            CodecFieldVal::U16(v) => Ok(i32::from(v)),
            CodecFieldVal::U32(v) => i32::try_from(v).map_err(|_| TiffError::InvalidTagValue {
                tag,
                message: format!("tag value {v} exceeds i32 range"),
            }),
            _ => Err(TiffError::InvalidTagValue {
                tag,
                message: "expected integer tag value".to_string(),
            }),
        }
    }
}

impl CompressionCodec for ZstdCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_ZSTD
    }

    fn name(&self) -> &str {
        "ZSTD"
    }

    fn supports_predictor(&self) -> bool {
        true
    }

    fn set_max_ratio(&mut self, max_ratio: u64) {
        self.max_ratio = max_ratio;
    }

    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        codec_fields_for_scheme(COMPRESSION_ZSTD)
    }

    fn vset_field(&mut self, tag: u32, val: CodecFieldVal) -> TiffResult<bool> {
        match tag {
            TIFFTAG_ZSTD_LEVEL => {
                let lvl = Self::codec_val_as_i32(tag, val)?;
                let (min_lvl, max_lvl) = Self::level_bounds();
                if !(min_lvl..=max_lvl).contains(&lvl) {
                    return Err(TiffError::InvalidTagValue {
                        tag,
                        message: format!(
                            "zstd compression level {lvl} out of range ({min_lvl}..={max_lvl})"
                        ),
                    });
                }
                self.level = lvl;
                Ok(true)
            }
            TIFFTAG_PREDICTOR => {
                let pred = Self::codec_val_as_i32(tag, val)?;
                let pred_u16 = u16::try_from(pred).map_err(|_| TiffError::InvalidTagValue {
                    tag,
                    message: format!("invalid predictor {pred}"),
                })?;
                PredictorKind::from_u16(pred_u16)?;
                self.predictor = Some(pred_u16);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        match tag {
            TIFFTAG_ZSTD_LEVEL => Some(CodecFieldVal::I32(self.level)),
            TIFFTAG_PREDICTOR => self.predictor.map(CodecFieldVal::U16),
            _ => None,
        }
    }

    fn setup_decode(
        &mut self,
        dir: &CodecDirSnapshot,
        _io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        self.validate_dir_predictor(dir)
    }

    fn pre_decode(&mut self, _sample: u16, _dir: &CodecDirSnapshot) -> TiffResult<()> {
        Ok(())
    }

    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        check_out_capacity(self.scheme(), self.name(), out.len(), chunk.expected_decoded_bytes)?;
        tracker.check_limit(chunk.expected_decoded_bytes, "ZstdCodec::decode_chunk")?;
        if input.is_empty() {
            return if out.is_empty() && chunk.expected_decoded_bytes == 0 {
                Ok(0)
            } else {
                Err(TiffError::Codec {
                    scheme: COMPRESSION_ZSTD,
                    message: "empty zstd compressed chunk".to_string(),
                })
            };
        }

        let bomb_guard = CompressionBombGuard::new(
            self.max_ratio,
            chunk.expected_decoded_bytes.max(out.len()),
        );
        bomb_guard.check_output(input.len(), chunk.expected_decoded_bytes as u64)?;

        // Validate declared frame content size before allocating streaming window state.
        // SAFETY: `input` is a valid byte slice of length `input.len()`.
        let content_size =
            unsafe { ffi::ZSTD_getFrameContentSize(input.as_ptr().cast::<c_void>(), input.len()) };
        if content_size == ffi::ZSTD_CONTENTSIZE_ERROR {
            return Err(TiffError::Codec {
                scheme: COMPRESSION_ZSTD,
                message: "invalid zstd frame header".to_string(),
            });
        }
        if content_size != ffi::ZSTD_CONTENTSIZE_UNKNOWN {
            // Permit overlong streams (`content_size > out.len()`) when within bomb ratio limits.
            bomb_guard.check_output(input.len(), content_size.min(out.len() as u64))?;
        }

        let cap = clamp_output_limit(out.len(), input.len(), self.max_ratio);

        let (window_log_max, limited_by_tracker) = Self::compute_window_log_max(tracker)?;
        let dctx = match self.dctx {
            Some(ref mut d) => d,
            None => self.dctx.insert(ZstdDCtxGuard::new()?),
        };
        dctx.prepare(window_log_max)?;

        let mut in_buf = ffi::ZstdInBuffer {
            src: input.as_ptr().cast::<c_void>(),
            size: input.len(),
            pos: 0,
        };
        let mut out_pos = 0usize;
        let mut probe = [0_u8; 1];

        loop {
            let prev_in = in_buf.pos;
            let probing = out_pos == cap && cap < out.len();
            let mut out_buf = if probing {
                ffi::ZstdOutBuffer {
                    dst: probe.as_mut_ptr().cast::<c_void>(),
                    size: 1,
                    pos: 0,
                }
            } else {
                ffi::ZstdOutBuffer {
                    dst: out[out_pos..cap].as_mut_ptr().cast::<c_void>(),
                    size: cap - out_pos,
                    pos: 0,
                }
            };
            match dctx.decompress_step(&mut in_buf, &mut out_buf) {
                Ok(rc) => {
                    if probing {
                        if out_buf.pos > 0 {
                            return Err(TiffError::CompressionBomb {
                                decoded: (out_pos as u64).saturating_add(1),
                                limit: cap as u64,
                            });
                        }
                    } else {
                        out_pos += out_buf.pos;
                    }
                    if rc == 0 {
                        // Stop after the first complete frame and ignore trailing garbage (`tif_zstd.c`).
                        bomb_guard.check_output(in_buf.pos, out_pos as u64)?;
                        tracker.check_limit(out_pos, "ZstdCodec::decode_chunk")?;
                        return Ok(out_pos);
                    }
                    if out_pos == out.len() && !out.is_empty() {
                        // Stream longer than strip filled `out` cleanly before end-of-frame.
                        tracker.check_limit(out_pos, "ZstdCodec::decode_chunk")?;
                        return Ok(out_pos);
                    }
                    if in_buf.pos == prev_in && out_buf.pos == 0 {
                        return Err(TiffError::Codec {
                            scheme: COMPRESSION_ZSTD,
                            message: "zstd stream incomplete or exceeds output buffer capacity"
                                .to_string(),
                        });
                    }
                }
                Err(code) => {
                    return Err(Self::map_decompress_err(
                        code,
                        limited_by_tracker,
                        window_log_max,
                        tracker,
                    ));
                }
            }
        }
    }

    fn setup_encode(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.validate_dir_predictor(dir)
    }

    fn pre_encode(&mut self, _sample: u16, _dir: &CodecDirSnapshot) -> TiffResult<()> {
        Ok(())
    }

    fn encode_chunk(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        _chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        // SAFETY: `ZSTD_compressBound` computes the worst-case output size from `input.len()`.
        let bound = check_zstd_code(
            unsafe { ffi::ZSTD_compressBound(input.len()) },
            "ZSTD_compressBound",
        )?;

        let level = self.level;
        let cctx = match self.cctx {
            Some(ref mut c) => c,
            None => self.cctx.insert(ZstdCCtxGuard::new()?),
        };
        cctx.set_level(level)?;
        encode_to_spare(out, bound, tracker, "ZstdCodec::encode_chunk", &mut |spare| {
            cctx.compress_into_uninit(input, spare)
        })
    }

    fn cleanup(&mut self) {
        self.predictor = None;
        self.cctx = None;
        self.dctx = None;
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}

#[cfg(test)]
#[path = "zstd_codec_tests.rs"]
mod tests;
