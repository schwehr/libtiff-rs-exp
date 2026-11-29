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

//! Deflate (`ZIP`) compression and decompression codecs for TIFF.
//!
//! Supports both [`COMPRESSION_ADOBE_DEFLATE`] (scheme 8) and legacy
//! [`COMPRESSION_DEFLATE`] (scheme 32946), using system `libdeflate` as the
//! primary zero-expansion fast path and [`crate::zlib_raw`] as the streaming
//! fallback / alternative subcodec path.

use std::ffi::{c_int, c_void};
use std::fmt;
use std::mem::MaybeUninit;
use std::ptr::NonNull;

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::{
    COMPRESSION_ADOBE_DEFLATE, COMPRESSION_DEFLATE, DEFLATE_SUBCODEC_LIBDEFLATE,
    DEFLATE_SUBCODEC_ZLIB, SAMPLEFORMAT_IEEEFP, TIFFTAG_DEFLATE_SUBCODEC, TIFFTAG_PREDICTOR,
    TIFFTAG_ZIPQUALITY,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, CodecIoContext};
use tiff_io::field::{codec_fields_for_scheme, FieldDescriptor};

use crate::codec::{check_out_capacity, ChunkInfo, CompressionBombGuard, CompressionCodec};
use crate::predictor::PredictorKind;
use crate::zlib_raw::{
    DeflateEncoder, InflateDecoder, ZLIB_BEST_COMPRESSION, ZLIB_DEFAULT_COMPRESSION,
};

/// Minimum valid value for `TIFFTAG_ZIPQUALITY` (default compression).
const MIN_ZIP_QUALITY: i32 = -1;
/// Maximum valid value for `TIFFTAG_ZIPQUALITY` (`libdeflate` maximum level).
const MAX_ZIP_QUALITY: i32 = 12;
/// Default `TIFFTAG_ZIPQUALITY` matching upstream `tif_zip.c`.
const DEFAULT_ZIP_QUALITY: i32 = -1;
/// Default `libdeflate` compression level corresponding to `zipquality == -1` (`tif_zip.c:436`).
const DEFAULT_LIBDEFLATE_LEVEL: i32 = 7;
/// Default compression bomb ratio limit (`RFC 1951` max Deflate ratio is ~1032:1).
const DEFAULT_MAX_BOMB_RATIO: u64 = 2048;
/// Upstream LibTIFF `TIFFGetMaxCompressionRatio` value for ZIP/Deflate (`tif_zip.c`).
const TIFF_ZIP_MAX_COMPRESSION_RATIO: u64 = 1032;

mod ffi {
    use std::ffi::{c_int, c_void};
    use std::marker::{PhantomData, PhantomPinned};

    /// Opaque handle representing `struct libdeflate_compressor`.
    #[repr(C)]
    pub(super) struct LibdeflateCompressor {
        _data: [u8; 0],
        _marker: PhantomData<(*mut u8, PhantomPinned)>,
    }

    /// Opaque handle representing `struct libdeflate_decompressor`.
    #[repr(C)]
    pub(super) struct LibdeflateDecompressor {
        _data: [u8; 0],
        _marker: PhantomData<(*mut u8, PhantomPinned)>,
    }

    pub(super) const LIBDEFLATE_SUCCESS: c_int = 0;

    extern "C" {
        pub(super) fn libdeflate_alloc_compressor(
            compression_level: c_int,
        ) -> *mut LibdeflateCompressor;
        pub(super) fn libdeflate_free_compressor(compressor: *mut LibdeflateCompressor);
        pub(super) fn libdeflate_zlib_compress(
            compressor: *mut LibdeflateCompressor,
            in_ptr: *const c_void,
            in_nbytes: usize,
            out_ptr: *mut c_void,
            out_nbytes_avail: usize,
        ) -> usize;
        pub(super) fn libdeflate_zlib_compress_bound(
            compressor: *mut LibdeflateCompressor,
            in_nbytes: usize,
        ) -> usize;

        pub(super) fn libdeflate_alloc_decompressor() -> *mut LibdeflateDecompressor;
        pub(super) fn libdeflate_free_decompressor(decompressor: *mut LibdeflateDecompressor);
        pub(super) fn libdeflate_zlib_decompress_ex(
            decompressor: *mut LibdeflateDecompressor,
            in_ptr: *const c_void,
            in_nbytes: usize,
            out_ptr: *mut c_void,
            out_nbytes_avail: usize,
            actual_in_nbytes_ret: *mut usize,
            actual_out_nbytes_ret: *mut usize,
        ) -> c_int;
    }
}

/// Selected Deflate backend implementation for `TIFFTAG_DEFLATE_SUBCODEC`.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeflateSubCodec {
    /// Standard zlib stream encoder/decoder (`crate::zlib_raw`).
    Zlib = DEFLATE_SUBCODEC_ZLIB,
    /// High-speed exact-buffer `libdeflate` backend.
    Libdeflate = DEFLATE_SUBCODEC_LIBDEFLATE,
}

impl DeflateSubCodec {
    fn from_i32(value: i32) -> TiffResult<Self> {
        match value {
            DEFLATE_SUBCODEC_ZLIB => Ok(Self::Zlib),
            DEFLATE_SUBCODEC_LIBDEFLATE => Ok(Self::Libdeflate),
            _ => Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_DEFLATE_SUBCODEC,
                message: format!(
                    "invalid DeflateSubCodec {value}; expected {DEFLATE_SUBCODEC_ZLIB} (zlib) or {DEFLATE_SUBCODEC_LIBDEFLATE} (libdeflate)"
                ),
            }),
        }
    }
}

pub(crate) fn non_null_handle<T>(raw: *mut T, op: &str) -> TiffResult<NonNull<T>> {
    NonNull::new(raw).ok_or_else(|| TiffError::Codec {
        scheme: COMPRESSION_ADOBE_DEFLATE,
        message: format!("{op} failed"),
    })
}

/// RAII owner for an allocated `libdeflate_compressor`.
#[derive(Debug)]
pub(crate) struct LibdeflateCompressorGuard {
    ptr: NonNull<ffi::LibdeflateCompressor>,
}

// SAFETY: A `libdeflate_compressor` holds self-contained compression state with no
// thread-local affinity, and `LibdeflateCompressorGuard` has exclusive ownership (`&mut self`
// required for FFI calls), so moving it across threads is safe.
unsafe impl Send for LibdeflateCompressorGuard {}

impl LibdeflateCompressorGuard {
    pub(crate) fn new(level: i32) -> TiffResult<Self> {
        // SAFETY: `libdeflate_alloc_compressor` takes an integer level and returns either a
        // valid pointer or NULL on invalid level / allocation failure.
        let raw = unsafe { ffi::libdeflate_alloc_compressor(level as c_int) };
        let ptr = non_null_handle(raw, &format!("libdeflate_alloc_compressor({level})"))?;
        Ok(Self { ptr })
    }

    fn compress_bound(&mut self, in_len: usize) -> usize {
        // SAFETY: `self.ptr` is non-null and uniquely owned by `self`.
        unsafe { ffi::libdeflate_zlib_compress_bound(self.ptr.as_ptr(), in_len) }
    }

    fn compress_raw(
        &mut self,
        input: &[u8],
        out_ptr: *mut c_void,
        out_len: usize,
    ) -> TiffResult<usize> {
        // SAFETY: `self.ptr` is uniquely owned; `input` and `out_ptr..out_ptr + out_len` are valid
        // non-overlapping byte regions passed accurately to libdeflate.
        let written = unsafe {
            ffi::libdeflate_zlib_compress(
                self.ptr.as_ptr(),
                input.as_ptr().cast::<c_void>(),
                input.len(),
                out_ptr,
                out_len,
            )
        };
        if written == 0 {
            return Err(TiffError::Codec {
                scheme: COMPRESSION_ADOBE_DEFLATE,
                message: "libdeflate_zlib_compress failed: insufficient output buffer".to_string(),
            });
        }
        Ok(written)
    }

    #[cfg(test)]
    pub(crate) fn compress_into(&mut self, input: &[u8], out: &mut [u8]) -> TiffResult<usize> {
        self.compress_raw(input, out.as_mut_ptr().cast::<c_void>(), out.len())
    }

    fn compress_into_uninit(
        &mut self,
        input: &[u8],
        out: &mut [MaybeUninit<u8>],
    ) -> TiffResult<usize> {
        self.compress_raw(input, out.as_mut_ptr().cast::<c_void>(), out.len())
    }
}

impl Drop for LibdeflateCompressorGuard {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was allocated by `libdeflate_alloc_compressor` and is freed once.
        unsafe {
            ffi::libdeflate_free_compressor(self.ptr.as_ptr());
        }
    }
}

/// RAII owner for an allocated `libdeflate_decompressor`.
#[derive(Debug)]
struct LibdeflateDecompressorGuard {
    ptr: NonNull<ffi::LibdeflateDecompressor>,
}

// SAFETY: A `libdeflate_decompressor` holds self-contained scratch buffers with no
// thread-local state, and `LibdeflateDecompressorGuard` owns it exclusively.
unsafe impl Send for LibdeflateDecompressorGuard {}

impl LibdeflateDecompressorGuard {
    fn new() -> TiffResult<Self> {
        // SAFETY: `libdeflate_alloc_decompressor` takes no arguments and returns a newly
        // allocated decompressor or NULL on OOM.
        let raw = unsafe { ffi::libdeflate_alloc_decompressor() };
        let ptr = non_null_handle(raw, "libdeflate_alloc_decompressor()")?;
        Ok(Self { ptr })
    }

    fn decompress_ex(&mut self, input: &[u8], out: &mut [u8]) -> Result<(usize, usize), c_int> {
        let mut actual_in: usize = 0;
        let mut actual_out: usize = 0;
        // SAFETY: `self.ptr` is uniquely owned; `input` and `out` are disjoint valid buffers, and
        // `actual_in` / `actual_out` are valid initialized stack locations.
        let rc = unsafe {
            ffi::libdeflate_zlib_decompress_ex(
                self.ptr.as_ptr(),
                input.as_ptr().cast::<c_void>(),
                input.len(),
                out.as_mut_ptr().cast::<c_void>(),
                out.len(),
                &mut actual_in,
                &mut actual_out,
            )
        };
        if rc == ffi::LIBDEFLATE_SUCCESS {
            Ok((actual_in, actual_out))
        } else {
            Err(rc)
        }
    }
}

pub(crate) fn clamp_output_limit(out_len: usize, input_len: usize, max_ratio: u64) -> usize {
    if max_ratio > 0 {
        let ratio_cap = (input_len as u64).saturating_mul(max_ratio);
        out_len.min(usize::try_from(ratio_cap).unwrap_or(usize::MAX))
    } else {
        out_len
    }
}

pub(crate) fn encode_to_spare(
    out: &mut Vec<u8>,
    bound: usize,
    tracker: &mut AllocTracker,
    module: &str,
    encode_fn: &mut dyn FnMut(&mut [MaybeUninit<u8>]) -> TiffResult<usize>,
) -> TiffResult<()> {
    let start = out.len();
    tracker.try_reserve_vec(out, bound, module)?;
    let spare = out.spare_capacity_mut();
    match encode_fn(&mut spare[..bound]) {
        Ok(written) => {
            // SAFETY: `encode_fn` wrote `written <= bound` initialized bytes into `spare[..bound]`.
            unsafe {
                out.set_len(start + written);
            }
            Ok(())
        }
        Err(err) => {
            out.truncate(start);
            Err(err)
        }
    }
}

impl Drop for LibdeflateDecompressorGuard {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was allocated by `libdeflate_alloc_decompressor` and is freed once.
        unsafe {
            ffi::libdeflate_free_decompressor(self.ptr.as_ptr());
        }
    }
}

/// TIFF Deflate (`COMPRESSION_ADOBE_DEFLATE` = 8, `COMPRESSION_DEFLATE` = 32946) codec.
pub struct DeflateCodec {
    scheme: u16,
    zip_quality: i32,
    subcodec: DeflateSubCodec,
    predictor: Option<u16>,
    max_ratio: u64,
    libdeflate_enc: Option<LibdeflateCompressorGuard>,
    libdeflate_dec: Option<LibdeflateDecompressorGuard>,
    zlib_enc: Option<DeflateEncoder>,
    zlib_dec: Option<InflateDecoder>,
}

impl fmt::Debug for DeflateCodec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeflateCodec")
            .field("scheme", &self.scheme)
            .field("zip_quality", &self.zip_quality)
            .field("subcodec", &self.subcodec)
            .field("predictor", &self.predictor)
            .field("max_ratio", &self.max_ratio)
            .field("has_libdeflate_enc", &self.libdeflate_enc.is_some())
            .field("has_libdeflate_dec", &self.libdeflate_dec.is_some())
            .field("has_zlib_enc", &self.zlib_enc.is_some())
            .field("has_zlib_dec", &self.zlib_dec.is_some())
            .finish()
    }
}

impl Clone for DeflateCodec {
    fn clone(&self) -> Self {
        Self {
            scheme: self.scheme,
            zip_quality: self.zip_quality,
            subcodec: self.subcodec,
            predictor: self.predictor,
            max_ratio: self.max_ratio,
            // Re-create stateful contexts lazily per clone rather than sharing raw handles.
            libdeflate_enc: None,
            libdeflate_dec: None,
            zlib_enc: None,
            zlib_dec: None,
        }
    }
}

impl DeflateCodec {
    /// Creates a new Deflate codec for [`COMPRESSION_ADOBE_DEFLATE`] (8) or
    /// [`COMPRESSION_DEFLATE`] (32946).
    pub fn new(scheme: u16) -> TiffResult<Self> {
        match scheme {
            COMPRESSION_ADOBE_DEFLATE | COMPRESSION_DEFLATE => Ok(Self {
                scheme,
                zip_quality: DEFAULT_ZIP_QUALITY,
                subcodec: DeflateSubCodec::Libdeflate,
                predictor: None,
                max_ratio: DEFAULT_MAX_BOMB_RATIO,
                libdeflate_enc: None,
                libdeflate_dec: None,
                zlib_enc: None,
                zlib_dec: None,
            }),
            _ => Err(TiffError::Codec {
                scheme,
                message: format!(
                    "unsupported compression scheme {scheme} for DeflateCodec (expected {COMPRESSION_ADOBE_DEFLATE} or {COMPRESSION_DEFLATE})"
                ),
            }),
        }
    }

    /// Creates a codec configured for [`COMPRESSION_ADOBE_DEFLATE`] (8).
    pub fn adobe_deflate() -> Self {
        Self::new(COMPRESSION_ADOBE_DEFLATE).expect("COMPRESSION_ADOBE_DEFLATE is valid")
    }

    /// Creates a codec configured for legacy [`COMPRESSION_DEFLATE`] (32946).
    pub fn legacy_deflate() -> Self {
        Self::new(COMPRESSION_DEFLATE).expect("COMPRESSION_DEFLATE is valid")
    }

    /// Returns the configured `TIFFTAG_ZIPQUALITY` (`-1..=12`).
    pub fn zip_quality(&self) -> i32 {
        self.zip_quality
    }

    /// Returns the active [`DeflateSubCodec`].
    pub fn subcodec(&self) -> DeflateSubCodec {
        self.subcodec
    }

    /// Returns the upstream `TIFFGetMaxCompressionRatio` bound for Deflate (`1032`).
    pub(crate) fn max_compression_ratio(&self, _dir: &CodecDirSnapshot) -> u64 {
        TIFF_ZIP_MAX_COMPRESSION_RATIO
    }

    pub(crate) fn effective_libdeflate_level(zip_quality: i32) -> i32 {
        match zip_quality {
            q if q < 0 => DEFAULT_LIBDEFLATE_LEVEL,
            q @ 6..=9 => q + 1,
            q => q.min(MAX_ZIP_QUALITY),
        }
    }

    fn effective_zlib_level(zip_quality: i32) -> i32 {
        if zip_quality < 0 {
            ZLIB_DEFAULT_COMPRESSION
        } else {
            zip_quality.min(ZLIB_BEST_COMPRESSION)
        }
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

    pub(crate) fn fallback_zlib_decode(
        &mut self,
        tail_in: &[u8],
        tail_out: &mut [u8],
        out_off: usize,
        total_in_len: usize,
        bomb_guard: CompressionBombGuard,
    ) -> TiffResult<usize> {
        let zdec = match self.zlib_dec {
            Some(ref mut dec) => dec,
            None => self.zlib_dec.insert(InflateDecoder::new()?),
        };
        let tail = zdec.decompress_prefix_bounded(tail_in, tail_out, bomb_guard.max_ratio)?;
        let total_out = out_off + tail;
        bomb_guard.check_output(total_in_len, total_out as u64)?;
        Ok(total_out)
    }

    fn decode_with_libdeflate_then_fallback(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        bomb_guard: CompressionBombGuard,
    ) -> TiffResult<usize> {
        let clamped_len = clamp_output_limit(out.len(), input.len(), bomb_guard.max_ratio);
        let dec = match self.libdeflate_dec {
            Some(ref mut dec) => dec,
            None => self.libdeflate_dec.insert(LibdeflateDecompressorGuard::new()?),
        };

        // Decode only the first complete zlib stream and ignore trailing bytes (`tif_zip.c` parity).
        match dec.decompress_ex(input, &mut out[..clamped_len]) {
            Ok((consumed, produced)) => {
                bomb_guard.check_output(consumed, produced as u64)?;
                Ok(produced)
            }
            Err(_) => {
                // Fall back to streaming zlib_raw on overlong strips (`LIBDEFLATE_INSUFFICIENT_SPACE`),
                // bomb limit hits, or edge streams rejected by libdeflate.
                self.fallback_zlib_decode(input, out, 0, input.len(), bomb_guard)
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

impl CompressionCodec for DeflateCodec {
    fn scheme(&self) -> u16 {
        self.scheme
    }

    fn name(&self) -> &str {
        if self.scheme == COMPRESSION_ADOBE_DEFLATE {
            "AdobeDeflate"
        } else {
            "Deflate"
        }
    }

    fn supports_predictor(&self) -> bool {
        true
    }

    fn set_max_ratio(&mut self, max_ratio: u64) {
        self.max_ratio = max_ratio;
    }

    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        codec_fields_for_scheme(COMPRESSION_ADOBE_DEFLATE)
    }

    fn max_compression_ratio(&self, dir: &CodecDirSnapshot) -> u64 {
        DeflateCodec::max_compression_ratio(self, dir)
    }

    fn vset_field(&mut self, tag: u32, val: CodecFieldVal) -> TiffResult<bool> {
        match tag {
            TIFFTAG_ZIPQUALITY => {
                let q = Self::codec_val_as_i32(tag, val)?;
                if !(MIN_ZIP_QUALITY..=MAX_ZIP_QUALITY).contains(&q) {
                    return Err(TiffError::InvalidTagValue {
                        tag,
                        message: format!(
                            "zip quality {q} out of range ({MIN_ZIP_QUALITY}..={MAX_ZIP_QUALITY})"
                        ),
                    });
                }
                if self.zip_quality != q {
                    self.zip_quality = q;
                    self.libdeflate_enc = None;
                    self.zlib_enc = None;
                }
                Ok(true)
            }
            TIFFTAG_DEFLATE_SUBCODEC => {
                let raw = Self::codec_val_as_i32(tag, val)?;
                self.subcodec = DeflateSubCodec::from_i32(raw)?;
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
            TIFFTAG_ZIPQUALITY => Some(CodecFieldVal::I32(self.zip_quality)),
            TIFFTAG_DEFLATE_SUBCODEC => Some(CodecFieldVal::I32(self.subcodec as i32)),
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
        check_out_capacity(self.scheme, self.name(), out.len(), chunk.expected_decoded_bytes)?;
        tracker.check_limit(chunk.expected_decoded_bytes, "DeflateCodec::decode_chunk")?;
        if input.is_empty() {
            return if out.is_empty() && chunk.expected_decoded_bytes == 0 {
                Ok(0)
            } else {
                Err(TiffError::Codec {
                    scheme: self.scheme,
                    message: "empty deflate input for non-empty output buffer".to_string(),
                })
            };
        }

        let bomb_guard = CompressionBombGuard::new(
            self.max_ratio,
            chunk.expected_decoded_bytes.max(out.len()),
        );
        bomb_guard.check_output(input.len(), chunk.expected_decoded_bytes as u64)?;

        match self.subcodec {
            DeflateSubCodec::Libdeflate => {
                self.decode_with_libdeflate_then_fallback(input, out, bomb_guard)
            }
            DeflateSubCodec::Zlib => {
                self.fallback_zlib_decode(input, out, 0, input.len(), bomb_guard)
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
        if self.subcodec == DeflateSubCodec::Zlib || self.zip_quality == 0 {
            let level = Self::effective_zlib_level(self.zip_quality);
            let enc = match self.zlib_enc {
                Some(ref mut e) => e,
                None => self.zlib_enc.insert(DeflateEncoder::new(level)?),
            };
            enc.compress_into(input, out, tracker)
        } else {
            let level = Self::effective_libdeflate_level(self.zip_quality);
            let comp = match self.libdeflate_enc {
                Some(ref mut c) => c,
                None => self
                    .libdeflate_enc
                    .insert(LibdeflateCompressorGuard::new(level)?),
            };
            let bound = comp.compress_bound(input.len());
            encode_to_spare(out, bound, tracker, "DeflateCodec::encode_chunk", &mut |spare| {
                comp.compress_into_uninit(input, spare)
            })
        }
    }

    fn cleanup(&mut self) {
        self.predictor = None;
        self.libdeflate_enc = None;
        self.libdeflate_dec = None;
        self.zlib_enc = None;
        self.zlib_dec = None;
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}

#[cfg(test)]
#[path = "deflate_tests.rs"]
mod tests;
