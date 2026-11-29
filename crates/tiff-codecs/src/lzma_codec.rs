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

//! LZMA2 (`COMPRESSION_LZMA` = 34925) `.xz` stream codec backed by system `liblzma`.
//!
//! Encodes single-stream `.xz` containers matching upstream `tif_lzma.c`
//! (`LZMA_CHECK_NONE`) with `TIFFTAG_LZMAPRESET` (`0..=9`, optional
//! `LZMA_PRESET_EXTREME` bit) and decodes with strict `memlimit` and
//! `CompressionBombGuard` bounds via RAII `Drop` guards (`lzma_end`).

use std::ffi::{c_char, c_uint, c_void, CStr};
use std::fmt;
use std::mem::{align_of, offset_of, size_of, MaybeUninit};
use std::ptr::{null, null_mut};

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::{COMPRESSION_LZMA, SAMPLEFORMAT_IEEEFP, TIFFTAG_LZMAPRESET, TIFFTAG_PREDICTOR};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, CodecIoContext};
use tiff_io::field::{codec_fields_for_scheme, FieldDescriptor};

use crate::codec::{check_out_capacity, ChunkInfo, CompressionBombGuard, CompressionCodec};
use crate::deflate::{clamp_output_limit, encode_to_spare};
use crate::predictor::PredictorKind;

/// Default LZMA preset matching `LZMA_PRESET_DEFAULT` (`6`) in upstream `tif_lzma.c`.
pub const LZMA_PRESET_DEFAULT: u32 = 6;
/// Extreme preset flag matching `LZMA_PRESET_EXTREME` (`1u32 << 31`).
pub const LZMA_PRESET_EXTREME: u32 = 1 << 31;
/// Mask extracting the preset level (`0..=9`).
const LZMA_PRESET_LEVEL_MASK: u32 = 0x1F;
/// Maximum numeric preset level.
const LZMA_PRESET_MAX_LEVEL: u32 = 9;
/// Default memory ceiling (128 MiB) when `AllocTracker` has no explicit cap.
/// Preset 9 requires ~67.2 MiB of decoder state.
const DEFAULT_DECODE_MEMLIMIT: u64 = 128 * 1024 * 1024;
/// Default compression bomb ratio limit (accommodates legitimate uniform strips under LZMA2).
const DEFAULT_MAX_BOMB_RATIO: u64 = 100_000;
/// Upstream LibTIFF `TIFFGetMaxCompressionRatio` value for LZMA (`1`).
const TIFF_LZMA_MAX_COMPRESSION_RATIO: u64 = 1;

pub(crate) mod ffi {
    use std::ffi::{c_char, c_uint, c_void};
    use std::ptr::{null, null_mut};

    pub(crate) const LZMA_OK: c_uint = 0;
    pub(crate) const LZMA_STREAM_END: c_uint = 1;
    pub(crate) const LZMA_MEMLIMIT_ERROR: c_uint = 6;

    pub(crate) const LZMA_FINISH: c_uint = 3;
    pub(crate) const LZMA_CHECK_NONE: c_uint = 0;

    pub(crate) const LZMA_FILTER_DELTA: u64 = 0x03;
    pub(crate) const LZMA_FILTER_LZMA2: u64 = 0x21;
    pub(crate) const LZMA_VLI_UNKNOWN: u64 = u64::MAX;
    pub(crate) const LZMA_DELTA_TYPE_BYTE: c_uint = 0;
    pub(crate) const LZMA_DELTA_DIST_MIN: u32 = 1;
    pub(crate) const LZMA_DELTA_DIST_MAX: u32 = 256;

    /// Exact ABI-compatible `lzma_filter` layout from `<lzma/filter.h>`.
    #[repr(C)]
    pub(crate) struct LzmaFilter {
        pub(crate) id: u64,
        pub(crate) options: *mut c_void,
    }

    /// Exact ABI-compatible `lzma_options_delta` layout from `<lzma/delta.h>`.
    #[repr(C)]
    pub(crate) struct LzmaOptionsDelta {
        pub(crate) type_: c_uint,
        pub(crate) dist: u32,
        pub(crate) reserved_int1: u32,
        pub(crate) reserved_int2: u32,
        pub(crate) reserved_int3: u32,
        pub(crate) reserved_int4: u32,
        pub(crate) reserved_ptr1: *mut c_void,
        pub(crate) reserved_ptr2: *mut c_void,
    }

    impl LzmaOptionsDelta {
        pub(crate) const fn zeroed() -> Self {
            Self {
                type_: 0,
                dist: 0,
                reserved_int1: 0,
                reserved_int2: 0,
                reserved_int3: 0,
                reserved_int4: 0,
                reserved_ptr1: null_mut(),
                reserved_ptr2: null_mut(),
            }
        }
    }

    /// Exact ABI-compatible `lzma_options_lzma` layout from `<lzma/lzma12.h>`.
    #[repr(C)]
    pub(crate) struct LzmaOptionsLzma {
        pub(crate) dict_size: u32,
        pub(crate) preset_dict: *const u8,
        pub(crate) preset_dict_size: u32,
        pub(crate) lc: u32,
        pub(crate) lp: u32,
        pub(crate) pb: u32,
        pub(crate) mode: c_uint,
        pub(crate) nice_len: u32,
        pub(crate) mf: c_uint,
        pub(crate) depth: u32,
        pub(crate) ext_flags: u32,
        pub(crate) ext_size_low: u32,
        pub(crate) ext_size_high: u32,
        pub(crate) reserved_int4: u32,
        pub(crate) reserved_int5: u32,
        pub(crate) reserved_int6: u32,
        pub(crate) reserved_int7: u32,
        pub(crate) reserved_int8: u32,
        pub(crate) reserved_enum1: c_uint,
        pub(crate) reserved_enum2: c_uint,
        pub(crate) reserved_enum3: c_uint,
        pub(crate) reserved_enum4: c_uint,
        pub(crate) reserved_ptr1: *mut c_void,
        pub(crate) reserved_ptr2: *mut c_void,
    }

    impl LzmaOptionsLzma {
        pub(crate) const fn zeroed() -> Self {
            Self {
                dict_size: 0,
                preset_dict: null(),
                preset_dict_size: 0,
                lc: 0,
                lp: 0,
                pb: 0,
                mode: 0,
                nice_len: 0,
                mf: 0,
                depth: 0,
                ext_flags: 0,
                ext_size_low: 0,
                ext_size_high: 0,
                reserved_int4: 0,
                reserved_int5: 0,
                reserved_int6: 0,
                reserved_int7: 0,
                reserved_int8: 0,
                reserved_enum1: 0,
                reserved_enum2: 0,
                reserved_enum3: 0,
                reserved_enum4: 0,
                reserved_ptr1: null_mut(),
                reserved_ptr2: null_mut(),
            }
        }
    }

    /// Exact ABI-compatible `lzma_stream` layout from `<lzma/base.h>`.
    #[repr(C)]
    pub(crate) struct LzmaStream {
        pub(crate) next_in: *const u8,
        pub(crate) avail_in: usize,
        pub(crate) total_in: u64,
        pub(crate) next_out: *mut u8,
        pub(crate) avail_out: usize,
        pub(crate) total_out: u64,
        pub(crate) allocator: *const c_void,
        pub(crate) internal: *mut c_void,
        pub(crate) reserved_ptr1: *mut c_void,
        pub(crate) reserved_ptr2: *mut c_void,
        pub(crate) reserved_ptr3: *mut c_void,
        pub(crate) reserved_ptr4: *mut c_void,
        pub(crate) seek_pos: u64,
        pub(crate) reserved_int2: u64,
        pub(crate) reserved_int3: usize,
        pub(crate) reserved_int4: usize,
        pub(crate) reserved_enum1: c_uint,
        pub(crate) reserved_enum2: c_uint,
    }

    impl LzmaStream {
        /// Returns an initialized zeroed stream matching `LZMA_STREAM_INIT`.
        pub(crate) const fn zeroed() -> Self {
            Self {
                next_in: null(),
                avail_in: 0,
                total_in: 0,
                next_out: null_mut(),
                avail_out: 0,
                total_out: 0,
                allocator: null(),
                internal: null_mut(),
                reserved_ptr1: null_mut(),
                reserved_ptr2: null_mut(),
                reserved_ptr3: null_mut(),
                reserved_ptr4: null_mut(),
                seek_pos: 0,
                reserved_int2: 0,
                reserved_int3: 0,
                reserved_int4: 0,
                reserved_enum1: 0,
                reserved_enum2: 0,
            }
        }
    }

    extern "C" {
        pub(crate) fn lzma_version_number() -> u32;
        pub(crate) fn lzma_version_string() -> *const c_char;
        pub(crate) fn lzma_lzma_preset(options: *mut LzmaOptionsLzma, preset: u32) -> u8;
        #[cfg(test)]
        pub(crate) fn lzma_easy_encoder(
            strm: *mut LzmaStream,
            preset: u32,
            check: c_uint,
        ) -> c_uint;
        pub(crate) fn lzma_stream_encoder(
            strm: *mut LzmaStream,
            filters: *const LzmaFilter,
            check: c_uint,
        ) -> c_uint;
        pub(crate) fn lzma_stream_decoder(
            strm: *mut LzmaStream,
            memlimit: u64,
            flags: u32,
        ) -> c_uint;
        pub(crate) fn lzma_code(strm: *mut LzmaStream, action: c_uint) -> c_uint;
        pub(crate) fn lzma_end(strm: *mut LzmaStream);
        pub(crate) fn lzma_memusage(strm: *const LzmaStream) -> u64;
        pub(crate) fn lzma_stream_buffer_bound(uncompressed_size: usize) -> usize;
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<ffi::LzmaFilter>() == 16);
    assert!(align_of::<ffi::LzmaFilter>() == 8);
    assert!(offset_of!(ffi::LzmaFilter, id) == 0);
    assert!(offset_of!(ffi::LzmaFilter, options) == 8);

    assert!(size_of::<ffi::LzmaOptionsDelta>() == 40);
    assert!(align_of::<ffi::LzmaOptionsDelta>() == 8);
    assert!(offset_of!(ffi::LzmaOptionsDelta, type_) == 0);
    assert!(offset_of!(ffi::LzmaOptionsDelta, dist) == 4);

    assert!(size_of::<ffi::LzmaOptionsLzma>() == 112);
    assert!(align_of::<ffi::LzmaOptionsLzma>() == 8);
    assert!(offset_of!(ffi::LzmaOptionsLzma, dict_size) == 0);
    assert!(offset_of!(ffi::LzmaOptionsLzma, lc) == 20);
    assert!(offset_of!(ffi::LzmaOptionsLzma, lp) == 24);
    assert!(offset_of!(ffi::LzmaOptionsLzma, pb) == 28);
    assert!(offset_of!(ffi::LzmaOptionsLzma, mode) == 32);
    assert!(offset_of!(ffi::LzmaOptionsLzma, nice_len) == 36);
    assert!(offset_of!(ffi::LzmaOptionsLzma, mf) == 40);
    assert!(offset_of!(ffi::LzmaOptionsLzma, depth) == 44);

    assert!(size_of::<ffi::LzmaStream>() == 136);
    assert!(align_of::<ffi::LzmaStream>() == 8);
    assert!(offset_of!(ffi::LzmaStream, next_in) == 0);
    assert!(offset_of!(ffi::LzmaStream, avail_in) == 8);
    assert!(offset_of!(ffi::LzmaStream, total_in) == 16);
    assert!(offset_of!(ffi::LzmaStream, next_out) == 24);
    assert!(offset_of!(ffi::LzmaStream, avail_out) == 32);
    assert!(offset_of!(ffi::LzmaStream, total_out) == 40);
    assert!(offset_of!(ffi::LzmaStream, allocator) == 48);
    assert!(offset_of!(ffi::LzmaStream, internal) == 56);
    assert!(offset_of!(ffi::LzmaStream, reserved_ptr1) == 64);
    assert!(offset_of!(ffi::LzmaStream, reserved_ptr2) == 72);
    assert!(offset_of!(ffi::LzmaStream, reserved_ptr3) == 80);
    assert!(offset_of!(ffi::LzmaStream, reserved_ptr4) == 88);
    assert!(offset_of!(ffi::LzmaStream, seek_pos) == 96);
    assert!(offset_of!(ffi::LzmaStream, reserved_int2) == 104);
    assert!(offset_of!(ffi::LzmaStream, reserved_int3) == 112);
    assert!(offset_of!(ffi::LzmaStream, reserved_int4) == 120);
    assert!(offset_of!(ffi::LzmaStream, reserved_enum1) == 128);
    assert!(offset_of!(ffi::LzmaStream, reserved_enum2) == 132);
};

/// RAII wrapper ensuring `lzma_end` runs on every scope exit or unwind.
///
/// The underlying `lzma_stream` is heap-pinned in a `Box` so its address remains
/// stable across Rust moves while reused across strips/tiles.
pub(crate) struct LzmaStreamGuard {
    stream: Box<ffi::LzmaStream>,
}

// SAFETY: `LzmaStreamGuard` exclusively owns its heap-pinned `lzma_stream` and all
// `liblzma` internal allocations; `liblzma` holds no thread-local state.
unsafe impl Send for LzmaStreamGuard {}

impl LzmaStreamGuard {
    pub(crate) fn new() -> Self {
        Self {
            stream: Box::new(ffi::LzmaStream::zeroed()),
        }
    }

    #[cfg(test)]
    pub(crate) fn init_easy_encoder(&mut self, preset: u32) -> TiffResult<()> {
        // SAFETY: `self.stream` is heap-pinned (`Box`) and initialized to `LZMA_STREAM_INIT`.
        let ret = unsafe { ffi::lzma_easy_encoder(&mut *self.stream, preset, ffi::LZMA_CHECK_NONE) };
        if ret != ffi::LZMA_OK {
            return Err(lzma_error(ret, "lzma_easy_encoder"));
        }
        Ok(())
    }

    pub(crate) fn init_delta_lzma2_encoder(
        &mut self,
        preset: u32,
        delta_dist: u32,
    ) -> TiffResult<()> {
        let mut opt_lzma = ffi::LzmaOptionsLzma::zeroed();
        // SAFETY: `opt_lzma` is zero-initialized and populated by `lzma_lzma_preset`.
        if unsafe { ffi::lzma_lzma_preset(&mut opt_lzma, preset) } != 0 {
            return Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_LZMAPRESET,
                message: format!("invalid LZMA preset 0x{preset:08x}"),
            });
        }
        let mut opt_delta = ffi::LzmaOptionsDelta {
            type_: ffi::LZMA_DELTA_TYPE_BYTE,
            dist: delta_dist,
            ..ffi::LzmaOptionsDelta::zeroed()
        };
        let filters = [
            ffi::LzmaFilter {
                id: ffi::LZMA_FILTER_DELTA,
                options: (&mut opt_delta as *mut ffi::LzmaOptionsDelta).cast::<c_void>(),
            },
            ffi::LzmaFilter {
                id: ffi::LZMA_FILTER_LZMA2,
                options: (&mut opt_lzma as *mut ffi::LzmaOptionsLzma).cast::<c_void>(),
            },
            ffi::LzmaFilter {
                id: ffi::LZMA_VLI_UNKNOWN,
                options: null_mut(),
            },
        ];
        // SAFETY: `self.stream` is heap-pinned and `filters` is valid and `LZMA_VLI_UNKNOWN`-
        // terminated; `lzma_stream_encoder` copies filter options internally during setup.
        let ret = unsafe {
            ffi::lzma_stream_encoder(&mut *self.stream, filters.as_ptr(), ffi::LZMA_CHECK_NONE)
        };
        if ret != ffi::LZMA_OK {
            return Err(lzma_error(ret, "lzma_stream_encoder"));
        }
        Ok(())
    }

    pub(crate) fn init_stream_decoder(&mut self, memlimit: u64, flags: u32) -> TiffResult<()> {
        // SAFETY: `self.stream` is heap-pinned (`Box`) and valid for `lzma_stream_decoder`.
        let ret = unsafe { ffi::lzma_stream_decoder(&mut *self.stream, memlimit, flags) };
        if ret != ffi::LZMA_OK {
            return Err(lzma_error(ret, "lzma_stream_decoder"));
        }
        Ok(())
    }

    fn code_finish_raw(
        &mut self,
        input: &[u8],
        out_ptr: *mut u8,
        out_len: usize,
    ) -> (c_uint, usize, usize) {
        self.stream.next_in = input.as_ptr();
        self.stream.avail_in = input.len();
        self.stream.next_out = out_ptr;
        self.stream.avail_out = out_len;
        // SAFETY: `self.stream` was initialized via `lzma_*_encoder` or `lzma_stream_decoder`;
        // `input` and `out_ptr..out_ptr + out_len` are disjoint valid buffers.
        let ret = unsafe { ffi::lzma_code(&mut *self.stream, ffi::LZMA_FINISH) };
        let written = out_len.saturating_sub(self.stream.avail_out);
        let consumed = input.len().saturating_sub(self.stream.avail_in);
        self.stream.next_in = null();
        self.stream.avail_in = 0;
        self.stream.next_out = null_mut();
        self.stream.avail_out = 0;
        (ret, written, consumed)
    }

    fn finish_encode_raw(
        &mut self,
        input: &[u8],
        out_ptr: *mut u8,
        out_len: usize,
    ) -> TiffResult<usize> {
        let (ret, written, _) = self.code_finish_raw(input, out_ptr, out_len);
        if ret != ffi::LZMA_STREAM_END {
            return Err(lzma_error(ret, "lzma_code(encode)"));
        }
        Ok(written)
    }

    fn finish_encode_uninit(
        &mut self,
        input: &[u8],
        out: &mut [MaybeUninit<u8>],
    ) -> TiffResult<usize> {
        self.finish_encode_raw(input, out.as_mut_ptr().cast::<u8>(), out.len())
    }

    #[cfg(test)]
    pub(crate) fn finish_encode(&mut self, input: &[u8], out: &mut [u8]) -> TiffResult<usize> {
        self.finish_encode_raw(input, out.as_mut_ptr(), out.len())
    }

    pub(crate) fn memusage(&self) -> u64 {
        // SAFETY: `self.stream` is a valid initialized `lzma_stream`.
        unsafe { ffi::lzma_memusage(&*self.stream) }
    }
}

impl Drop for LzmaStreamGuard {
    fn drop(&mut self) {
        // SAFETY: `lzma_end` is safe to call on any `LzmaStream` initialized via `zeroed()` or
        // an `lzma_*_encoder`/`lzma_*_decoder` initializer, and frees all internal state once.
        unsafe {
            ffi::lzma_end(&mut *self.stream);
        }
    }
}

pub(crate) fn lzma_ret_label(ret: c_uint) -> &'static str {
    match ret {
        0 => "LZMA_OK",
        1 => "LZMA_STREAM_END",
        2 => "LZMA_NO_CHECK",
        3 => "LZMA_UNSUPPORTED_CHECK",
        4 => "LZMA_GET_CHECK",
        5 => "LZMA_MEM_ERROR",
        6 => "LZMA_MEMLIMIT_ERROR",
        7 => "LZMA_FORMAT_ERROR",
        8 => "LZMA_OPTIONS_ERROR",
        9 => "LZMA_DATA_ERROR",
        10 => "LZMA_BUF_ERROR",
        11 => "LZMA_PROG_ERROR",
        _ => "LZMA_UNKNOWN_ERROR",
    }
}

pub(crate) fn lzma_error(ret: c_uint, op: &str) -> TiffError {
    TiffError::Codec {
        scheme: COMPRESSION_LZMA,
        message: format!("{op} failed with {} ({ret})", lzma_ret_label(ret)),
    }
}

pub(crate) fn stream_buffer_bound(in_len: usize) -> TiffResult<usize> {
    // SAFETY: `lzma_stream_buffer_bound` takes a byte count and returns the bound (or 0 on overflow).
    let bound = unsafe { ffi::lzma_stream_buffer_bound(in_len) };
    if bound == 0 {
        return Err(TiffError::integer_overflow("LzmaCodec::encode_chunk"));
    }
    Ok(bound)
}

#[cfg(test)]
pub(crate) fn encode_with_guard(preset: u32, input: &[u8], out: &mut [u8]) -> TiffResult<usize> {
    let mut guard = LzmaStreamGuard::new();
    guard.init_easy_encoder(preset)?;
    guard.finish_encode(input, out)
}

pub(crate) fn delta_dist_for_bps(bits_per_sample: u16) -> u32 {
    if bits_per_sample != 0 && bits_per_sample.is_multiple_of(8) {
        u32::from(bits_per_sample / 8)
            .clamp(ffi::LZMA_DELTA_DIST_MIN, ffi::LZMA_DELTA_DIST_MAX)
    } else {
        ffi::LZMA_DELTA_DIST_MIN
    }
}

/// TIFF LZMA2 (`COMPRESSION_LZMA` = 34925) `.xz` compression and decompression codec.
pub struct LzmaCodec {
    preset: u32,
    predictor: Option<u16>,
    max_ratio: u64,
    enc_stream: Option<LzmaStreamGuard>,
    dec_stream: Option<LzmaStreamGuard>,
}

impl fmt::Debug for LzmaCodec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LzmaCodec")
            .field("preset", &self.preset)
            .field("predictor", &self.predictor)
            .field("max_ratio", &self.max_ratio)
            .field("has_enc_stream", &self.enc_stream.is_some())
            .field("has_dec_stream", &self.dec_stream.is_some())
            .finish()
    }
}

impl Clone for LzmaCodec {
    fn clone(&self) -> Self {
        Self {
            preset: self.preset,
            predictor: self.predictor,
            max_ratio: self.max_ratio,
            // Re-create stateful contexts lazily per clone rather than sharing raw streams.
            enc_stream: None,
            dec_stream: None,
        }
    }
}

impl Default for LzmaCodec {
    fn default() -> Self {
        Self::new()
    }
}

impl LzmaCodec {
    /// Creates a new `LzmaCodec` with `LZMA_PRESET_DEFAULT` (`6`).
    pub fn new() -> Self {
        Self {
            preset: LZMA_PRESET_DEFAULT,
            predictor: None,
            max_ratio: DEFAULT_MAX_BOMB_RATIO,
            enc_stream: None,
            dec_stream: None,
        }
    }

    /// Returns the upstream `TIFFGetMaxCompressionRatio` bound for LZMA (`1`).
    pub(crate) fn max_compression_ratio(&self, _dir: &CodecDirSnapshot) -> u64 {
        TIFF_LZMA_MAX_COMPRESSION_RATIO
    }

    /// Returns the runtime `liblzma` version number (`lzma_version_number()`).
    pub fn library_version_number() -> u32 {
        // SAFETY: `lzma_version_number` takes no arguments and returns a static version u32.
        unsafe { ffi::lzma_version_number() }
    }

    /// Returns the runtime `liblzma` version string (`lzma_version_string()`).
    pub fn library_version_string() -> &'static str {
        // SAFETY: `lzma_version_string` returns a static NUL-terminated ASCII C string.
        let ptr: *const c_char = unsafe { ffi::lzma_version_string() };
        // SAFETY: pointer is static and valid for `'static`.
        unsafe { CStr::from_ptr(ptr) }
            .to_str()
            .unwrap_or("unknown")
    }

    /// Returns the configured `TIFFTAG_LZMAPRESET` value (`0..=9`, optionally `| LZMA_PRESET_EXTREME`).
    pub fn preset(&self) -> u32 {
        self.preset
    }

    fn validate_preset(preset: u32) -> TiffResult<u32> {
        let extra_flags = preset & !(LZMA_PRESET_EXTREME | LZMA_PRESET_LEVEL_MASK);
        let level = preset & LZMA_PRESET_LEVEL_MASK;
        if extra_flags != 0 || level > LZMA_PRESET_MAX_LEVEL {
            return Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_LZMAPRESET,
                message: format!(
                    "invalid LZMA preset 0x{preset:08x}; expected level 0..={LZMA_PRESET_MAX_LEVEL} with optional LZMA_PRESET_EXTREME"
                ),
            });
        }
        Ok(preset)
    }

    fn alloc_limit_error(tracker: &AllocTracker, requested: usize) -> TiffError {
        let max_single = tracker.max_single();
        let max_cum = tracker.max_cumulated();
        if max_single > 0 && requested > max_single {
            TiffError::single_alloc_limit("LzmaCodec::decode_chunk", requested, max_single)
        } else {
            TiffError::AllocationLimitExceeded {
                module: std::borrow::Cow::Borrowed("LzmaCodec::decode_chunk"),
                requested,
                current: tracker.current_cumulated(),
                limit: max_cum,
                cumulated: true,
            }
        }
    }

    fn compute_decode_memlimit(tracker: &AllocTracker) -> TiffResult<(u64, bool)> {
        let max_single = tracker.max_single();
        let max_cum = tracker.max_cumulated();
        if max_single == 0 && max_cum == 0 {
            return Ok((DEFAULT_DECODE_MEMLIMIT, false));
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

        if budget == 0 {
            return Err(Self::alloc_limit_error(tracker, 1));
        }

        Ok((budget as u64, true))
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

    fn memlimit_exceeded_err(
        guard: &LzmaStreamGuard,
        memlimit: u64,
        limited_by_tracker: bool,
        tracker: &AllocTracker,
    ) -> TiffError {
        let needed = guard.memusage().min(usize::MAX as u64) as usize;
        let requested = needed.max((memlimit.min(usize::MAX as u64) as usize).saturating_add(1));
        if limited_by_tracker {
            Self::alloc_limit_error(tracker, requested)
        } else {
            TiffError::Codec {
                scheme: COMPRESSION_LZMA,
                message: format!(
                    "LZMA decoder memory usage ({needed} bytes) exceeds limit ({memlimit} bytes)"
                ),
            }
        }
    }

    fn probe_over_ratio_limit(
        guard: &mut LzmaStreamGuard,
        tail_in: &[u8],
        produced: usize,
        cap: usize,
    ) -> TiffResult<usize> {
        let mut probe = [0_u8; 1];
        let (p_ret, p_written, p_consumed) = guard.code_finish_raw(tail_in, probe.as_mut_ptr(), 1);
        if p_written > 0 {
            return Err(TiffError::CompressionBomb {
                decoded: (produced as u64).saturating_add(1),
                limit: cap as u64,
            });
        }
        if p_ret == ffi::LZMA_STREAM_END {
            Ok(p_consumed)
        } else {
            Err(lzma_error(p_ret, "lzma_code(decode)"))
        }
    }
}

impl CompressionCodec for LzmaCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_LZMA
    }

    fn name(&self) -> &str {
        "LZMA"
    }

    fn supports_predictor(&self) -> bool {
        true
    }

    fn set_max_ratio(&mut self, max_ratio: u64) {
        self.max_ratio = max_ratio;
    }

    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        codec_fields_for_scheme(COMPRESSION_LZMA)
    }

    fn max_compression_ratio(&self, dir: &CodecDirSnapshot) -> u64 {
        LzmaCodec::max_compression_ratio(self, dir)
    }

    fn vset_field(&mut self, tag: u32, val: CodecFieldVal) -> TiffResult<bool> {
        match tag {
            TIFFTAG_LZMAPRESET => {
                let raw = match val {
                    CodecFieldVal::I32(v) => v as u32,
                    CodecFieldVal::U32(v) => v,
                    CodecFieldVal::U16(v) => u32::from(v),
                    _ => {
                        return Err(TiffError::InvalidTagValue {
                            tag,
                            message: "expected integer preset value".to_string(),
                        });
                    }
                };
                self.preset = Self::validate_preset(raw)?;
                Ok(true)
            }
            TIFFTAG_PREDICTOR => {
                let pred = match val {
                    CodecFieldVal::I32(v) => u16::try_from(v).ok(),
                    CodecFieldVal::U16(v) => Some(v),
                    CodecFieldVal::U32(v) => u16::try_from(v).ok(),
                    _ => None,
                }
                .ok_or_else(|| TiffError::InvalidTagValue {
                    tag,
                    message: "expected valid predictor integer".to_string(),
                })?;
                PredictorKind::from_u16(pred)?;
                self.predictor = Some(pred);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        match tag {
            TIFFTAG_LZMAPRESET => Some(CodecFieldVal::I32(self.preset as i32)),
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
        tracker.check_limit(chunk.expected_decoded_bytes, "LzmaCodec::decode_chunk")?;
        if input.is_empty() {
            return if out.is_empty() && chunk.expected_decoded_bytes == 0 {
                Ok(0)
            } else {
                Err(TiffError::Codec {
                    scheme: COMPRESSION_LZMA,
                    message: "empty LZMA compressed chunk".to_string(),
                })
            };
        }

        let bomb_guard = CompressionBombGuard::new(
            self.max_ratio,
            chunk.expected_decoded_bytes.max(out.len()),
        );
        bomb_guard.check_output(input.len(), chunk.expected_decoded_bytes as u64)?;
        let cap = clamp_output_limit(out.len(), input.len(), self.max_ratio);

        let (memlimit, limited_by_tracker) = Self::compute_decode_memlimit(tracker)?;
        let guard = self.dec_stream.get_or_insert_with(LzmaStreamGuard::new);
        guard.init_stream_decoder(memlimit, 0)?;

        let (ret, produced, mut consumed) =
            guard.code_finish_raw(input, out[..cap].as_mut_ptr(), cap);
        match ret {
            ffi::LZMA_STREAM_END => {}
            ffi::LZMA_MEMLIMIT_ERROR => {
                return Err(Self::memlimit_exceeded_err(
                    guard,
                    memlimit,
                    limited_by_tracker,
                    tracker,
                ));
            }
            ffi::LZMA_OK => {
                if produced == out.len() && !out.is_empty() {
                    // Overlong last strip filled `out` cleanly before end-of-stream (`tif_lzma.c`).
                    consumed = input.len();
                } else if produced == cap && cap < out.len() {
                    consumed +=
                        Self::probe_over_ratio_limit(guard, &input[consumed..], produced, cap)?;
                } else {
                    return Err(TiffError::Codec {
                        scheme: COMPRESSION_LZMA,
                        message: "truncated LZMA stream".to_string(),
                    });
                }
            }
            other => return Err(lzma_error(other, "lzma_code(decode)")),
        }
        bomb_guard.check_output(consumed, produced as u64)?;
        tracker.check_limit(produced, "LzmaCodec::decode_chunk")?;
        Ok(produced)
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
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        let bound = stream_buffer_bound(input.len())?;
        let preset = self.preset;
        let delta_dist = delta_dist_for_bps(chunk.bits_per_sample);
        let guard = self.enc_stream.get_or_insert_with(LzmaStreamGuard::new);
        guard.init_delta_lzma2_encoder(preset, delta_dist)?;
        encode_to_spare(out, bound, tracker, "LzmaCodec::encode_chunk", &mut |spare| {
            guard.finish_encode_uninit(input, spare)
        })
    }

    fn cleanup(&mut self) {
        self.predictor = None;
        self.enc_stream = None;
        self.dec_stream = None;
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}

#[cfg(test)]
#[path = "lzma_codec_tests.rs"]
mod tests;
