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

use std::ffi::{c_char, c_int, c_uint, c_ulonglong, c_void, CStr};
use std::ptr;

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::{
    COMPRESSION_LERC, LERC_ADD_COMPRESSION_DEFLATE, LERC_ADD_COMPRESSION_NONE,
    LERC_ADD_COMPRESSION_ZSTD, LERC_VERSION_2_4, PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE,
    SAMPLEFORMAT_IEEEFP, SAMPLEFORMAT_INT, SAMPLEFORMAT_UINT, TIFFTAG_LERC_ADD_COMPRESSION,
    TIFFTAG_LERC_MAXZERROR, TIFFTAG_LERC_PARAMETERS, TIFFTAG_LERC_VERSION, TIFFTAG_ZIPQUALITY,
    TIFFTAG_ZSTD_LEVEL,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, CodecIoContext};
use tiff_io::field::{codec_fields_for_scheme, FieldDescriptor};

use crate::codec::{check_out_capacity, ChunkInfo, CompressionBombGuard, CompressionCodec};
use crate::zlib_raw::{zlib_compress_into, zlib_decompress_bounded, ZLIB_DEFAULT_COMPRESSION};

#[cfg(test)]
#[path = "lerc_codec_tests.rs"]
mod lerc_codec_tests;

const LERC_MODULE: &str = "LERC";
const LERC_DEFAULT_ZSTD_LEVEL: i32 = 9;
const LERC_INFO_LEN: usize = 11;
const LERC_MAGIC: &[u8; 6] = b"Lerc2 ";
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
const ZSTD_CONTENTSIZE_UNKNOWN: u64 = u64::MAX;
const ZSTD_CONTENTSIZE_ERROR: u64 = u64::MAX - 1;
const ZSTD_STAGE_LEN: usize = 16 * 1024;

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
}

#[repr(C)]
struct ZstdInBuffer {
    src: *const c_void,
    size: usize,
    pos: usize,
}

#[repr(C)]
struct ZstdOutBuffer {
    dst: *mut c_void,
    size: usize,
    pos: usize,
}

#[repr(C)]
struct ZstdDCtx {
    _private: [u8; 0],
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

    fn ZSTD_maxCLevel() -> c_int;
    fn ZSTD_compressBound(src_size: usize) -> usize;
    fn ZSTD_compress(
        dst: *mut c_void,
        dst_capacity: usize,
        src: *const c_void,
        src_size: usize,
        compression_level: c_int,
    ) -> usize;
    fn ZSTD_getFrameContentSize(src: *const c_void, src_size: usize) -> c_ulonglong;
    fn ZSTD_isError(result: usize) -> c_uint;
    fn ZSTD_getErrorName(result: usize) -> *const c_char;
    fn ZSTD_createDCtx() -> *mut ZstdDCtx;
    fn ZSTD_freeDCtx(dctx: *mut ZstdDCtx) -> usize;
    fn ZSTD_decompressStream(
        dctx: *mut ZstdDCtx,
        output: *mut ZstdOutBuffer,
        input: *mut ZstdInBuffer,
    ) -> usize;
}

struct ZstdDCtxGuard(*mut ZstdDCtx);

impl Drop for ZstdDCtxGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was created by `ZSTD_createDCtx` and is freed exactly once.
            unsafe {
                let _ = ZSTD_freeDCtx(self.0);
            }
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
            message: format!(
                "Unsupported LERC version {version} (expected {LERC_VERSION_2_4})"
            ),
        });
    }
    Ok(())
}

fn validate_add_compression(tag: u32, add_comp: u32) -> TiffResult<()> {
    if add_comp
        > LERC_ADD_COMPRESSION_ZSTD as u32
    {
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

fn compute_lerc_blob_cap(expected_decoded_bytes: usize, tracker: &AllocTracker) -> usize {
    let base = expected_decoded_bytes
        .saturating_add(expected_decoded_bytes / 4)
        .saturating_add(4096);
    let mut cap = base;
    if tracker.max_single() > 0 {
        cap = cap.min(tracker.max_single());
    }
    if tracker.max_cumulated() > 0 {
        let rem = tracker.max_cumulated().saturating_sub(tracker.current_cumulated());
        cap = cap.min(rem);
    }
    cap.max(expected_decoded_bytes)
}

fn zstd_compress_into(
    input: &[u8],
    level: i32,
    out: &mut Vec<u8>,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    // SAFETY: `ZSTD_compressBound` is a pure size calculation.
    let bound = unsafe { ZSTD_compressBound(input.len()) };
    tracker.try_reserve_vec(out, bound, LERC_MODULE)?;
    let start = out.len();
    out.resize(start + bound, 0);
    // SAFETY: `out[start..start + bound]` is writable and `input` is readable for `input.len()`.
    let written = unsafe {
        ZSTD_compress(
            out[start..].as_mut_ptr().cast::<c_void>(),
            bound,
            input.as_ptr().cast::<c_void>(),
            input.len(),
            level as c_int,
        )
    };
    if let Err(err) = check_zstd_res("ZSTD_compress", written) {
        out.truncate(start);
        return Err(err);
    }
    out.truncate(start + written);
    Ok(())
}

fn zstd_decompress_bounded(
    input: &[u8],
    cap: usize,
    tracker: &mut AllocTracker,
) -> TiffResult<Vec<u8>> {
    if input.len() < 4 {
        return Err(lerc_err("Truncated ZSTD payload inside LERC chunk"));
    }
    // SAFETY: `input` is at least 4 readable bytes.
    let fcs = unsafe { ZSTD_getFrameContentSize(input.as_ptr().cast::<c_void>(), input.len()) };
    if fcs == ZSTD_CONTENTSIZE_ERROR {
        return Err(lerc_err("Invalid ZSTD frame header inside LERC chunk"));
    }
    if fcs != ZSTD_CONTENTSIZE_UNKNOWN && fcs > cap as u64 {
        return Err(TiffError::CompressionBomb {
            decoded: fcs,
            limit: cap as u64,
        });
    }

    // SAFETY: `ZSTD_createDCtx` allocates a new ZSTD decompression context or returns null.
    let dctx_guard = ZstdDCtxGuard(unsafe { ZSTD_createDCtx() });
    if dctx_guard.0.is_null() {
        return Err(TiffError::out_of_memory(LERC_MODULE, 0));
    }

    let mut out = Vec::new();
    let mut stage = [0_u8; ZSTD_STAGE_LEN];
    let mut in_buf = ZstdInBuffer {
        src: input.as_ptr().cast::<c_void>(),
        size: input.len(),
        pos: 0,
    };

    loop {
        let mut out_buf = ZstdOutBuffer {
            dst: stage.as_mut_ptr().cast::<c_void>(),
            size: stage.len(),
            pos: 0,
        };
        // SAFETY: `dctx_guard.0` is initialized, `in_buf` bounds `input`, `out_buf` bounds `stage`.
        let rc = unsafe { ZSTD_decompressStream(dctx_guard.0, &mut out_buf, &mut in_buf) };
        if let Err(err) = check_zstd_res("ZSTD_decompressStream", rc) {
            tracker.free_vec_bytes(out);
            return Err(err);
        }

        let produced = out_buf.pos;
        if produced > 0 {
            let new_total = out.len().saturating_add(produced);
            if new_total > cap {
                tracker.free_vec_bytes(out);
                return Err(TiffError::CompressionBomb {
                    decoded: new_total as u64,
                    limit: cap as u64,
                });
            }
            if let Err(err) = tracker.try_reserve_vec(&mut out, produced, LERC_MODULE) {
                tracker.free_vec_bytes(out);
                return Err(err);
            }
            out.extend_from_slice(&stage[..produced]);
        }

        if rc == 0 && in_buf.pos == in_buf.size {
            return Ok(out);
        }
        if rc > 0 && in_buf.pos == in_buf.size && out_buf.pos < stage.len() {
            tracker.free_vec_bytes(out);
            return Err(lerc_err("Truncated ZSTD frame inside LERC chunk"));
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

/// Configuration for [`LercCodec`] (`COMPRESSION_LERC = 34887`).
#[derive(Debug, Clone, PartialEq)]
pub struct LercConfig {
    /// LERC codec version (`TIFFTAG_LERC_VERSION = 65565`, default `4` = `LERC_VERSION_2_4`).
    pub version: u32,
    /// Additional compression wrapper (`TIFFTAG_LERC_ADD_COMPRESSION = 65566`, `0..=2`, default `0`).
    pub add_compression: u32,
    /// Maximum allowed per-pixel error (`TIFFTAG_LERC_MAXZERROR = 65567`, `0.0` = lossless).
    pub max_z_error: f64,
    /// Zlib level when `add_compression == 1` (`TIFFTAG_ZIPQUALITY = 65557`, default `-1`).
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
                message: format!("Invalid LERC maxZError {} (expected finite >= 0.0)", self.max_z_error),
            });
        }
        if self.zip_quality != -1 && !(0..=9).contains(&self.zip_quality) {
            return Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_ZIPQUALITY,
                message: format!(
                    "Invalid LERC ZipQuality {} (expected -1 or 0..=9)",
                    self.zip_quality
                ),
            });
        }
        let max_z = zstd_max_clevel();
        if !(1..=max_z).contains(&self.zstd_level) {
            return Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_ZSTD_LEVEL,
                message: format!("Invalid LERC ZSTD level {} (expected 1..={max_z})", self.zstd_level),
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
                if q != -1 && !(0..=9).contains(&q) {
                    return Err(TiffError::InvalidTagValue {
                        tag,
                        message: format!("Invalid ZipQuality {q} (expected -1 or 0..=9)"),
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

/// Encodes a contiguous chunk of typed pixels into a LERC (plus optional Deflate/Zstd wrapper)
/// payload, appending onto `out` and accounting allocations in `tracker`.
pub fn encode_lerc(
    input: &[u8],
    out: &mut Vec<u8>,
    chunk: &ChunkInfo,
    cfg: &LercConfig,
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

    let align = dt.elem_size();
    let aligned_storage = if !(input.as_ptr() as usize).is_multiple_of(align) {
        let (mut buf, tracked) = alloc_aligned_u64(expected_bytes, tracker)?;
        // SAFETY: `buf` is a freshly allocated `Vec<u64>` spanning at least `expected_bytes` bytes.
        let dst_bytes = unsafe {
            std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<u8>(), expected_bytes)
        };
        dst_bytes.copy_from_slice(&input[..expected_bytes]);
        Some((buf, tracked))
    } else {
        None
    };
    let data_ptr: *const c_void = match &aligned_storage {
        Some((buf, _)) => buf.as_ptr().cast::<c_void>(),
        None => input.as_ptr().cast::<c_void>(),
    };

    let raw_res = encode_raw_lerc_blob(data_ptr, dt, n_depth, n_cols, n_rows, cfg, tracker);
    if let Some((_, tracked)) = aligned_storage {
        tracker.record_free(tracked);
    }
    let raw_lerc = raw_res?;

    let enc_res = match cfg.add_compression as i32 {
        LERC_ADD_COMPRESSION_NONE => tracker
            .try_reserve_vec(out, raw_lerc.len(), LERC_MODULE)
            .map(|_| out.extend_from_slice(&raw_lerc)),
        LERC_ADD_COMPRESSION_DEFLATE => {
            zlib_compress_into(&raw_lerc, cfg.zip_quality, out, tracker).map_err(map_zlib_err)
        }
        _ => zstd_compress_into(&raw_lerc, cfg.zstd_level, out, tracker),
    };
    tracker.free_vec_bytes(raw_lerc);
    enc_res
}

fn encode_raw_lerc_blob(
    data_ptr: *const c_void,
    dt: LercDataType,
    n_depth: c_int,
    n_cols: c_int,
    n_rows: c_int,
    cfg: &LercConfig,
    tracker: &mut AllocTracker,
) -> TiffResult<Vec<u8>> {
    let mut comp_bytes: c_uint = 0;
    // SAFETY: `data_ptr` is aligned to `dt.elem_size()` and points to `n_cols * n_rows * n_depth`
    // readable elements matching `dt`.
    let sz_status = unsafe {
        lerc_computeCompressedSizeForVersion(
            data_ptr,
            cfg.version as c_int,
            dt as c_uint,
            n_depth,
            n_cols,
            n_rows,
            1,
            0,
            ptr::null(),
            cfg.max_z_error,
            &mut comp_bytes,
        )
    };
    map_lerc_status("lerc_computeCompressedSizeForVersion", sz_status)?;

    let comp_len = comp_bytes as usize;
    let mut raw_lerc = tracker.alloc_bytes(comp_len as isize, LERC_MODULE)?;
    let mut written: c_uint = 0;
    // SAFETY: `data_ptr` and `raw_lerc` (`comp_len` writable bytes) are valid for the call.
    let enc_status = unsafe {
        lerc_encodeForVersion(
            data_ptr,
            cfg.version as c_int,
            dt as c_uint,
            n_depth,
            n_cols,
            n_rows,
            1,
            0,
            ptr::null(),
            cfg.max_z_error,
            raw_lerc.as_mut_ptr(),
            comp_bytes,
            &mut written,
        )
    };
    if let Err(err) = map_lerc_status("lerc_encodeForVersion", enc_status) {
        tracker.free_vec_bytes(raw_lerc);
        return Err(err);
    }
    raw_lerc.truncate((written as usize).min(raw_lerc.len()));
    Ok(raw_lerc)
}

fn decode_lerc_with_mode(
    input: &[u8],
    out: &mut [u8],
    chunk: &ChunkInfo,
    cfg: &LercConfig,
    add_compression_explicit: bool,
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

    let lerc_blob_cap = compute_lerc_blob_cap(expected_bytes, tracker);
    let mut owned_blob: Option<Vec<u8>> = None;
    let blob: &[u8] = match effective_add as i32 {
        LERC_ADD_COMPRESSION_NONE => input,
        LERC_ADD_COMPRESSION_DEFLATE => {
            let mut tmp = tracker.alloc_bytes(lerc_blob_cap as isize, LERC_MODULE)?;
            let n = match zlib_decompress_bounded(input, &mut tmp, 0) {
                Ok(n) => n,
                Err(e) => {
                    tracker.free_vec_bytes(tmp);
                    return Err(map_zlib_err(e));
                }
            };
            tmp.truncate(n);
            owned_blob = Some(tmp);
            owned_blob.as_deref().unwrap_or(&[])
        }
        _ => {
            let tmp = zstd_decompress_bounded(input, lerc_blob_cap, tracker)?;
            owned_blob = Some(tmp);
            owned_blob.as_deref().unwrap_or(&[])
        }
    };

    let res = decode_raw_lerc_blob(blob, out, dt, n_depth, n_cols, n_rows, expected_bytes, tracker);
    if let Some(tmp) = owned_blob {
        tracker.free_vec_bytes(tmp);
    }
    res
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

    if info[INFO_VERSION] == 0
        || info[INFO_DATA_TYPE] != dt as u32
        || info[INFO_NDIM] != n_depth as u32
        || info[INFO_NDEPTH] != n_depth as u32
        || info[INFO_NCOLS] != n_cols as u32
        || info[INFO_NROWS] != n_rows as u32
        || info[INFO_NBANDS] != 1
        || info[INFO_NMASKS] != 0
        || info[INFO_NUSES_NODATA] != 0
        || (info[INFO_BLOB_SIZE] as usize) > blob.len()
    {
        return Err(lerc_err(format!(
            "LERC blob header mismatch: ver={}, dt={}, nDim={}, nDepth={}, cols={}, rows={}, bands={}, masks={}, usesNoData={}, blobSz={} (expected dt={}, depth={}, {}x{}, bands=1, len<={})",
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

    let align = dt.elem_size();
    let needs_align = !(out.as_mut_ptr() as usize).is_multiple_of(align);
    let mut aligned_buf = if needs_align {
        let (buf, tracked) = alloc_aligned_u64(expected_bytes, tracker)?;
        Some((buf, tracked))
    } else {
        None
    };

    let dst_ptr: *mut c_void = match aligned_buf.as_mut() {
        Some((buf, _)) => buf.as_mut_ptr().cast::<c_void>(),
        None => out.as_mut_ptr().cast::<c_void>(),
    };

    // SAFETY: `blob` is validated by `lerc_getBlobInfo`, and `dst_ptr` is aligned to `align`
    // with `expected_bytes` writable bytes matching `(n_depth, n_cols, n_rows, 1, dt)`.
    let dec_status = unsafe {
        lerc_decode(
            blob.as_ptr(),
            blob_len_u32,
            0,
            ptr::null_mut(),
            n_depth,
            n_cols,
            n_rows,
            1,
            dt as c_uint,
            dst_ptr,
        )
    };
    let dec_res = map_lerc_status("lerc_decode", dec_status);

    if let Some((buf, tracked)) = aligned_buf {
        if dec_res.is_ok() {
            // SAFETY: `buf` has at least `expected_bytes` initialized bytes after `lerc_decode`.
            let src_bytes =
                unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), expected_bytes) };
            out[..expected_bytes].copy_from_slice(src_bytes);
        }
        tracker.record_free(tracked);
    }

    dec_res.map(|()| expected_bytes)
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
    decode_lerc_with_mode(input, out, chunk, cfg, true, tracker)
}

/// [`CompressionCodec`] implementation for `COMPRESSION_LERC` (`34887`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LercCodec {
    config: LercConfig,
    has_lerc_parameters: bool,
    add_compression_explicit: bool,
}

impl LercCodec {
    /// Creates a new [`LercCodec`] with default lossless settings (`version = 4`,
    /// `add_compression = 0`, `max_z_error = 0.0`).
    pub const fn new() -> Self {
        Self {
            config: LercConfig::new(),
            has_lerc_parameters: false,
            add_compression_explicit: false,
        }
    }

    /// Creates a [`LercCodec`] from an explicit [`LercConfig`].
    pub const fn with_config(config: LercConfig) -> Self {
        Self {
            config,
            has_lerc_parameters: true,
            add_compression_explicit: true,
        }
    }

    /// Returns a shared reference to the underlying [`LercConfig`].
    pub const fn config(&self) -> &LercConfig {
        &self.config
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
        validate_dir_layout(dir)
    }

    fn setup_encode(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        validate_dir_layout(dir)
    }

    fn pre_decode(&mut self, _sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        validate_dir_layout(dir)
    }

    fn pre_encode(&mut self, _sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        validate_dir_layout(dir)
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
        match tag {
            TIFFTAG_LERC_PARAMETERS if !self.has_lerc_parameters => None,
            _ => self.config.vget_field(tag),
        }
    }

    fn cleanup(&mut self) {
        let max_ratio = self.config.max_ratio;
        let max_decoded_bytes = self.config.max_decoded_bytes;
        self.config = LercConfig::new()
            .with_max_ratio(max_ratio)
            .with_max_decoded_bytes(max_decoded_bytes);
        self.has_lerc_parameters = false;
        self.add_compression_explicit = false;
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
        decode_lerc_with_mode(
            input,
            out,
            chunk,
            &self.config,
            self.add_compression_explicit,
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
        encode_lerc(input, out, chunk, &self.config, tracker)
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}
