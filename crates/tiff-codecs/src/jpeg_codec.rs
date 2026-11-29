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
use std::ptr;

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::tags::{
    COMPRESSION_JPEG, JPEGCOLORMODE_RAW, JPEGCOLORMODE_RGB, JPEGTABLESMODE_HUFF,
    JPEGTABLESMODE_QUANT, PHOTOMETRIC_MINISBLACK, PHOTOMETRIC_RGB, PHOTOMETRIC_SEPARATED,
    PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE, TIFFTAG_BITSPERSAMPLE,
    TIFFTAG_IMAGELENGTH, TIFFTAG_JPEGCOLORMODE, TIFFTAG_JPEGQUALITY, TIFFTAG_JPEGTABLES,
    TIFFTAG_JPEGTABLESMODE, TIFFTAG_PHOTOMETRIC, TIFFTAG_PLANARCONFIG, TIFFTAG_SAMPLESPERPIXEL,
    TIFFTAG_YCBCRSUBSAMPLING,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, CodecIoContext};
use tiff_io::field::{codec_fields_for_scheme, FieldDescriptor};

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

const ERR_BUF_LEN: usize = 256;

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
}

extern "C" {
    fn libtiff_rs_jpeg_free_buf(buf: *mut u8);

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

pub(crate) struct OwnedJpegBuf {
    ptr: *mut u8,
    len: usize,
}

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
    #[allow(clippy::manual_is_multiple_of)]
    let row_bytes = if rows <= 1 {
        yblock_bytes / u64::from(v)
    } else if total_u64 % u64::from(rows) == 0 {
        total_u64 / u64::from(rows)
    } else {
        yblock_bytes / u64::from(v)
    };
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

/// [`CompressionCodec`] implementation for TIFF Technical Note #2 JPEG (`COMPRESSION_JPEG = 7`).
#[derive(Debug, Clone)]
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
    current_sample: u16,
    jpeg_tables: Option<Vec<u8>>,
    jpeg_tables_explicit: bool,
    max_mem_bytes: i64,
    max_ratio: u64,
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
            current_sample: 0,
            jpeg_tables: None,
            jpeg_tables_explicit: false,
            max_mem_bytes: 0,
            max_ratio: 0,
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

    fn mcu_extents(&self) -> (u32, u32) {
        if self.photometric == PHOTOMETRIC_YCBCR && self.planar_config == PLANARCONFIG_CONTIG {
            let h = u32::from(self.ycbcr_subsampling[0].max(1));
            let v = u32::from(self.ycbcr_subsampling[1].max(1));
            (8 * h, 8 * v)
        } else {
            (8, 8)
        }
    }

    fn sync_from_dir(&mut self, dir: &CodecDirSnapshot) {
        self.photometric = dir.photometric;
        self.samples_per_pixel = dir.samples_per_pixel;
        self.planar_config = dir.planar_config;
        self.bits_per_sample = dir.bits_per_sample;
        self.image_length = dir.length;
        self.ycbcr_subsampling = dir.ycbcr_subsampling;
        if dir.jpeg_tables.is_some() && !self.jpeg_tables_explicit {
            self.jpeg_tables = dir.jpeg_tables.clone();
        }
    }

    fn encode_params_for_dir(
        photometric: u16,
        spp: u16,
        planar: u16,
        color_mode: i32,
        sub: [u16; 2],
    ) -> TiffResult<(i32, i32, i32, i32)> {
        if planar == PLANARCONFIG_SEPARATE {
            if spp == 0 {
                return Err(jpeg_err("SamplesPerPixel must be non-zero"));
            }
            if photometric == PHOTOMETRIC_YCBCR {
                return Ok((JPEG_ENC_MODE_YCBCR_FROM_RGB, 3, 1, 1));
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
            _ => Err(TiffError::Unsupported(format!(
                "JPEG unsupported SamplesPerPixel={spp}"
            ))),
        }
    }

    fn ensure_encode_tables(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        if self.tables_mode == 0 {
            if !self.jpeg_tables_explicit {
                self.jpeg_tables = None;
            }
            return Ok(());
        }
        if self.jpeg_tables_explicit {
            return Ok(());
        }
        let (enc_mode, comp, h, v) = Self::encode_params_for_dir(
            dir.photometric,
            dir.samples_per_pixel,
            dir.planar_config,
            self.color_mode,
            dir.ycbcr_subsampling,
        )?;
        let owned = jpeg_bridge_encode_tables(
            COMPRESSION_JPEG,
            self.quality,
            self.tables_mode,
            enc_mode,
            comp,
            h,
            v,
            self.max_mem_bytes,
        )?;
        self.jpeg_tables = Some(owned.as_slice().to_vec());
        Ok(())
    }

    fn validate_encode_dir(&self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        if dir.bits_per_sample != 8 {
            return Err(TiffError::Unsupported(format!(
                "JPEG only supports 8-bit samples, got BitsPerSample={}",
                dir.bits_per_sample
            )));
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
        let _ = Self::encode_params_for_dir(
            dir.photometric,
            dir.samples_per_pixel,
            dir.planar_config,
            self.color_mode,
            dir.ycbcr_subsampling,
        )?;

        let (mcu_w, mcu_h) = if dir.photometric == PHOTOMETRIC_YCBCR
            && dir.planar_config == PLANARCONFIG_CONTIG
        {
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
}

impl CompressionCodec for JpegCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_JPEG
    }

    fn name(&self) -> &str {
        "JPEG"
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

    fn default_strip_size(&self, s: u32) -> u32 {
        let (_, mcu_h) = self.mcu_extents();
        round_up_mcu(s, mcu_h)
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
        if dir.bits_per_sample != 8 {
            return Err(TiffError::Unsupported(format!(
                "JPEG only supports 8-bit samples, got BitsPerSample={}",
                dir.bits_per_sample
            )));
        }
        self.max_mem_bytes = effective_jpeg_max_mem(io.tracker());
        self.sync_from_dir(dir);

        if !dir.read_mode {
            self.validate_encode_dir(dir)?;
            self.ensure_encode_tables(dir)?;
            dir.jpeg_tables = self.jpeg_tables.clone();
            return Ok(());
        }

        // Read-mode JPEGFixupTagsSubsampling: peek strip/tile 0 SOF to verify/fix YCbCrSubsampling.
        let strip0 = match (io.strile_offset(0), io.strile_byte_count(0)) {
            (Ok(off), Ok(cnt)) if off > 0 && cnt > 0 => {
                let len = usize::try_from(cnt).map_err(|_| TiffError::integer_overflow("JPEG"))?;
                let mut buf = Vec::new();
                io.tracker().try_reserve_vec(&mut buf, len, "JPEG")?;
                buf.resize(len, 0);
                let read_res = io.read_raw_at(off, &mut buf);
                io.tracker().record_free(len);
                let n = read_res?;
                buf.truncate(n);
                Some(buf)
            }
            (Err(TiffError::Unsupported(_)), _) | (_, Err(TiffError::Unsupported(_))) => None,
            (Err(e), _) => return Err(e),
            (_, Err(e)) => return Err(e),
            _ => None,
        };

        let tables_ref = dir.jpeg_tables.as_deref();
        if tables_ref.is_some() || strip0.is_some() {
            let hdr = jpeg_bridge_peek_header(
                COMPRESSION_JPEG,
                tables_ref,
                strip0.as_deref(),
                self.max_mem_bytes,
            )?;
            if hdr.saw_sof != 0 {
                if hdr.data_precision != 8 {
                    return Err(TiffError::Unsupported(format!(
                        "JPEG only supports 8-bit precision, got {}",
                        hdr.data_precision
                    )));
                }
                if dir.photometric == PHOTOMETRIC_YCBCR
                    && dir.planar_config == PLANARCONFIG_CONTIG
                    && dir.samples_per_pixel == 3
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
                            vec![DiagArg::U32(u32::from(sub[0])), DiagArg::U32(u32::from(sub[1]))],
                        ));
                        dir.ycbcr_subsampling = sub;
                        self.ycbcr_subsampling = sub;
                    }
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
        if dir.samples_per_pixel == 0
            || (dir.planar_config == PLANARCONFIG_CONTIG && !matches!(dir.samples_per_pixel, 1 | 3 | 4))
        {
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
        self.max_mem_bytes = effective_jpeg_max_mem(io.tracker());
        self.sync_from_dir(dir);
        Ok(())
    }

    fn setup_encode(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.validate_encode_dir(dir)?;
        self.sync_from_dir(dir);
        self.ensure_encode_tables(dir)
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
                if self.quality != q && !self.jpeg_tables_explicit {
                    self.jpeg_tables = None;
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
                if self.tables_mode != m && !self.jpeg_tables_explicit {
                    self.jpeg_tables = None;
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
                Ok(true)
            }
            TIFFTAG_PHOTOMETRIC => {
                if let Some(p) = val.as_u16() {
                    if self.photometric != p && !self.jpeg_tables_explicit {
                        self.jpeg_tables = None;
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
        let (decode_mode, expected_bytes) = if !is_separate
            && chunk.photometric == PHOTOMETRIC_YCBCR
            && chunk.samples_per_pixel == 3
        {
            if self.color_mode == JPEGCOLORMODE_RGB {
                let total = checked_plane_bytes(COMPRESSION_JPEG, chunk.width, chunk.rows, 3)?;
                (JPEG_DECODE_MODE_RGB, total)
            } else {
                let hdr = jpeg_bridge_peek_header(
                    COMPRESSION_JPEG,
                    self.jpeg_tables.as_deref(),
                    Some(input),
                    effective_jpeg_max_mem_with_override(tracker, self.max_mem_bytes),
                )?;
                let sub = [u16::from(hdr.h_samp[0]), u16::from(hdr.v_samp[0])];
                let (_, total) = ycbcr_packed_layout(COMPRESSION_JPEG, chunk.width, chunk.rows, sub)?;
                (JPEG_DECODE_MODE_RAW_YCBCR, total)
            }
        } else {
            let mode = if !is_separate && chunk.photometric == PHOTOMETRIC_RGB {
                JPEG_DECODE_MODE_RGB
            } else {
                JPEG_DECODE_MODE_NATIVE
            };
            let total = checked_plane_bytes(
                COMPRESSION_JPEG,
                chunk.width,
                chunk.rows,
                expected_components as usize,
            )?;
            (mode, total)
        };

        CompressionBombGuard::new(self.max_ratio, 0)
            .check_output(input.len(), expected_bytes as u64)?;
        check_out_capacity(COMPRESSION_JPEG, self.name(), out.len(), expected_bytes)?;
        tracker.check_limit(expected_bytes, "JPEGDecode")?;

        let max_mem = effective_jpeg_max_mem_with_override(tracker, self.max_mem_bytes);
        jpeg_bridge_decode(
            COMPRESSION_JPEG,
            self.jpeg_tables.as_deref(),
            input,
            chunk.width,
            chunk.rows,
            expected_components,
            decode_mode,
            false,
            max_mem,
            out,
        )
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
        let (enc_mode, comp, h, v, sep_id, needed_in) = if is_separate {
            let mode = if chunk.photometric == PHOTOMETRIC_YCBCR {
                JPEG_ENC_MODE_YCBCR_FROM_RGB
            } else {
                JPEG_ENC_MODE_GRAY
            };
            let needed = checked_plane_bytes(COMPRESSION_JPEG, chunk.width, chunk.rows, 1)?;
            (mode, 1_i32, 1_i32, 1_i32, i32::from(self.current_sample), needed)
        } else {
            let (mode, comp, h, v) = Self::encode_params_for_dir(
                chunk.photometric,
                chunk.samples_per_pixel,
                chunk.planar_config,
                self.color_mode,
                self.ycbcr_subsampling,
            )?;
            let needed = if mode == JPEG_ENC_MODE_RAW_YCBCR {
                ycbcr_packed_layout(COMPRESSION_JPEG, chunk.width, chunk.rows, self.ycbcr_subsampling)?.1
            } else {
                checked_plane_bytes(COMPRESSION_JPEG, chunk.width, chunk.rows, comp as usize)?
            };
            (mode, comp, h, v, -1_i32, needed)
        };

        if input.len() < needed_in {
            return Err(jpeg_err(format!(
                "JPEG encode input {} smaller than expected {} bytes",
                input.len(),
                needed_in
            )));
        }

        let suppress_mask = if self.jpeg_tables.is_some() {
            self.tables_mode
        } else {
            0
        };
        let max_mem = effective_jpeg_max_mem_with_override(tracker, self.max_mem_bytes);
        let encoded = jpeg_bridge_encode_image(
            COMPRESSION_JPEG,
            input,
            chunk.width,
            chunk.rows,
            comp,
            enc_mode,
            self.quality,
            suppress_mask,
            h,
            v,
            0,
            sep_id,
            max_mem,
        )?;
        let bytes = encoded.as_slice();
        tracker.try_reserve_vec(out, bytes.len(), "JPEGEncode")?;
        out.extend_from_slice(bytes);
        Ok(())
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}
