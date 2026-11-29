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

//! Pixar companded 11-bit logarithmic + horizontal differencing + zlib codec
//! (`COMPRESSION_PIXARLOG = 32909`), matching upstream LibTIFF `tif_pixarlog.c`.

#![deny(unsafe_code)]

use core::fmt;
use std::sync::OnceLock;

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::{
    COMPRESSION_PIXARLOG, PIXARLOGDATAFMT_11BITLOG, PIXARLOGDATAFMT_12BITPICIO,
    PIXARLOGDATAFMT_16BIT, PIXARLOGDATAFMT_8BIT, PIXARLOGDATAFMT_8BITABGR, PIXARLOGDATAFMT_FLOAT,
    PLANARCONFIG_SEPARATE, PREDICTOR_HORIZONTAL, PREDICTOR_NONE, SAMPLEFORMAT_IEEEFP,
    SAMPLEFORMAT_INT, SAMPLEFORMAT_UINT, TIFFTAG_BITSPERSAMPLE, TIFFTAG_PIXARLOGDATAFMT,
    TIFFTAG_PIXARLOGQUALITY, TIFFTAG_PREDICTOR, TIFFTAG_SAMPLEFORMAT, TIFFTAG_ZIPQUALITY,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, CodecIoContext};
use tiff_io::field::{codec_fields_for_scheme, FieldDescriptor};
use tiff_io::tag_value::TagValue;

use crate::codec::{
    apply_tracked_field, check_out_capacity, host_is_big_endian, ChunkInfo, CompressionBombGuard,
    CompressionCodec, UserChunkLayout,
};
use crate::zlib_raw::{DeflateEncoder, InflateDecoder, ZLIB_DEFAULT_COMPRESSION};

#[cfg(test)]
#[path = "pixarlog_tests.rs"]
mod pixarlog_tests;

const TSIZE: usize = 2048;
const ONE: i32 = 1250;
const LINEAR_CUTOFF: usize = 250;
const LOG_STEP: f64 = 0.004;
const FLTSIZE: usize = 27_300;

/// User-facing sample data format controlled by `TIFFTAG_PIXARLOGDATAFMT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixarLogDataFmt {
    /// Unsigned 8-bit samples (`PIXARLOGDATAFMT_8BIT = 0`).
    Bit8,
    /// ABGR-ordered unsigned 8-bit samples (`PIXARLOGDATAFMT_8BITABGR = 1`).
    Bit8Abgr,
    /// Raw 11-bit logarithmic values in `u16` (`PIXARLOGDATAFMT_11BITLOG = 2`).
    Bit11Log,
    /// 12-bit PICIO integers (`1.0 == 2048`, clamped `0..=3071`) (`PIXARLOGDATAFMT_12BITPICIO = 3`).
    Bit12Picio,
    /// Unsigned 16-bit linear samples (`PIXARLOGDATAFMT_16BIT = 4`).
    Bit16,
    /// 32-bit IEEE floating-point linear samples (`PIXARLOGDATAFMT_FLOAT = 5`).
    Float,
}

impl PixarLogDataFmt {
    /// Parses a `PIXARLOGDATAFMT_*` integer constant.
    pub fn from_i32(value: i32) -> TiffResult<Self> {
        match value {
            PIXARLOGDATAFMT_8BIT => Ok(Self::Bit8),
            PIXARLOGDATAFMT_8BITABGR => Ok(Self::Bit8Abgr),
            PIXARLOGDATAFMT_11BITLOG => Ok(Self::Bit11Log),
            PIXARLOGDATAFMT_12BITPICIO => Ok(Self::Bit12Picio),
            PIXARLOGDATAFMT_16BIT => Ok(Self::Bit16),
            PIXARLOGDATAFMT_FLOAT => Ok(Self::Float),
            _ => Err(pixar_err(format!("unsupported PixarLogDataFmt value {value}"))),
        }
    }

    /// Returns the raw `PIXARLOGDATAFMT_*` integer constant.
    pub const fn as_i32(self) -> i32 {
        match self {
            Self::Bit8 => PIXARLOGDATAFMT_8BIT,
            Self::Bit8Abgr => PIXARLOGDATAFMT_8BITABGR,
            Self::Bit11Log => PIXARLOGDATAFMT_11BITLOG,
            Self::Bit12Picio => PIXARLOGDATAFMT_12BITPICIO,
            Self::Bit16 => PIXARLOGDATAFMT_16BIT,
            Self::Float => PIXARLOGDATAFMT_FLOAT,
        }
    }

    /// Returns the number of bytes occupied by a single user sample in this format.
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::Bit8 | Self::Bit8Abgr => 1,
            Self::Bit11Log | Self::Bit12Picio | Self::Bit16 => 2,
            Self::Float => 4,
        }
    }
}

/// Configuration state for `COMPRESSION_PIXARLOG` (`32909`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PixarLogConfig {
    /// User sample format (`TIFFTAG_PIXARLOGDATAFMT`, default `Bit8`).
    pub data_fmt: PixarLogDataFmt,
    /// Zlib compression level (`TIFFTAG_ZIPQUALITY` / `TIFFTAG_PIXARLOGQUALITY`, default `-1`).
    pub zip_quality: i32,
    /// Predictor tag (`TIFFTAG_PREDICTOR`, `PREDICTOR_NONE` or `PREDICTOR_HORIZONTAL`).
    pub predictor: u16,
    /// Byte order of multi-byte user sample buffers (`Bit11Log`, `Bit12Picio`, `Bit16`, `Float`).
    pub big_endian: bool,
    /// Optional compression-bomb ratio guard (`0` = disabled, bounded by expected chunk bytes).
    pub max_ratio: u64,
}

impl Default for PixarLogConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl PixarLogConfig {
    /// Creates a default [`PixarLogConfig`] (`Bit8`, default zlib quality `-1`, `PREDICTOR_NONE`).
    pub const fn new() -> Self {
        Self {
            data_fmt: PixarLogDataFmt::Bit8,
            zip_quality: ZLIB_DEFAULT_COMPRESSION,
            predictor: PREDICTOR_NONE,
            big_endian: false,
            max_ratio: 0,
        }
    }

    /// Builder setter for [`Self::data_fmt`].
    pub const fn with_data_fmt(mut self, data_fmt: PixarLogDataFmt) -> Self {
        self.data_fmt = data_fmt;
        self
    }

    /// Builder setter for [`Self::zip_quality`].
    pub const fn with_zip_quality(mut self, zip_quality: i32) -> Self {
        self.zip_quality = zip_quality;
        self
    }

    /// Builder setter for [`Self::predictor`].
    pub const fn with_predictor(mut self, predictor: u16) -> Self {
        self.predictor = predictor;
        self
    }

    /// Builder setter for [`Self::big_endian`].
    pub const fn with_big_endian(mut self, big_endian: bool) -> Self {
        self.big_endian = big_endian;
        self
    }

    /// Builder setter for [`Self::max_ratio`].
    pub const fn with_max_ratio(mut self, max_ratio: u64) -> Self {
        self.max_ratio = max_ratio;
        self
    }

    /// Handles `TIFFTAG_PIXARLOGDATAFMT`, `TIFFTAG_ZIPQUALITY`, `TIFFTAG_PIXARLOGQUALITY`, and
    /// `TIFFTAG_PREDICTOR`.
    pub fn vset_field(&mut self, tag: u32, val: &CodecFieldVal) -> TiffResult<bool> {
        match tag {
            TIFFTAG_PIXARLOGDATAFMT => {
                let raw = val
                    .as_i32()
                    .ok_or_else(|| pixar_err("PixarLogDataFmt requires integer value"))?;
                self.data_fmt = PixarLogDataFmt::from_i32(raw)?;
                Ok(true)
            }
            TIFFTAG_ZIPQUALITY | TIFFTAG_PIXARLOGQUALITY => {
                let q = val
                    .as_i32()
                    .ok_or_else(|| pixar_err("PixarLogQuality requires integer value"))?;
                if q != -1 && !(0..=9).contains(&q) {
                    return Err(pixar_err(format!(
                        "invalid PixarLog zlib quality {q} (expected -1 or 0..=9)"
                    )));
                }
                self.zip_quality = q;
                Ok(true)
            }
            TIFFTAG_PREDICTOR => {
                let p = val
                    .as_u16()
                    .ok_or_else(|| pixar_err("Predictor requires u16 value"))?;
                if !matches!(p, PREDICTOR_NONE | PREDICTOR_HORIZONTAL) {
                    return Err(pixar_err(format!(
                        "unsupported PixarLog Predictor {p} (expected 1 or 2)"
                    )));
                }
                self.predictor = p;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Retrieves `TIFFTAG_PIXARLOGDATAFMT`, `TIFFTAG_ZIPQUALITY`, `TIFFTAG_PIXARLOGQUALITY`, or
    /// `TIFFTAG_PREDICTOR`.
    pub fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        match tag {
            TIFFTAG_PIXARLOGDATAFMT => Some(CodecFieldVal::I32(self.data_fmt.as_i32())),
            TIFFTAG_ZIPQUALITY | TIFFTAG_PIXARLOGQUALITY => {
                Some(CodecFieldVal::I32(self.zip_quality))
            }
            TIFFTAG_PREDICTOR => Some(CodecFieldVal::U16(self.predictor)),
            _ => None,
        }
    }
}

struct PixarLogTables {
    lin_step: f64,
    to_linear_f: [f32; TSIZE + 1],
    to_linear_16: [u16; TSIZE],
    to_linear_12: [u16; TSIZE],
    to_linear_8: [u8; TSIZE],
    from_8: [u16; 256],
    from_14: [u16; 16384],
    from_lt2: Vec<u16>,
}

fn fill_midpoint_table(dst: &mut [u16], scale: f64, to_linear_f: &[f32; TSIZE + 1]) {
    let mut j = 0_usize;
    for (i, slot) in dst.iter_mut().enumerate() {
        let v = (i as f64) * scale;
        let vv = v * v;
        while j + 1 < TSIZE
            && vv > f64::from(to_linear_f[j]) * f64::from(to_linear_f[j + 1])
        {
            j += 1;
        }
        *slot = j as u16;
    }
}

#[inline]
fn encode_float_sample(val: f64, lut: &PixarLogTables) -> u16 {
    if !val.is_finite() {
        return if val.is_sign_positive() && val.is_infinite() {
            (TSIZE - 1) as u16
        } else {
            0
        };
    }
    if val <= 0.0 {
        return 0;
    }
    if val < 2.0 {
        let idx = ((val / lut.lin_step) as usize).min(lut.from_lt2.len() - 1);
        return lut.from_lt2[idx];
    }
    ((val.ln() / LOG_STEP + f64::from(ONE)) + 0.5).clamp(0.0, (TSIZE - 1) as f64) as u16
}

fn tables() -> &'static PixarLogTables {
    static LUT: OnceLock<PixarLogTables> = OnceLock::new();
    LUT.get_or_init(|| {
        let lin_step = (-4.0_f64).exp() / (LINEAR_CUTOFF as f64);
        let t_scale = (-5.0_f64).exp();

        let mut to_linear_f = [0.0_f32; TSIZE + 1];
        let mut to_linear_16 = [0_u16; TSIZE];
        let mut to_linear_12 = [0_u16; TSIZE];
        let mut to_linear_8 = [0_u8; TSIZE];

        for i in 0..TSIZE {
            let lin = if i < LINEAR_CUTOFF {
                (i as f64) * lin_step
            } else {
                ((i as f64) * LOG_STEP).exp() * t_scale
            };
            let f = lin as f32;
            to_linear_f[i] = f;
            let v16 = f64::from(f) * 65535.0 + 0.5;
            to_linear_16[i] = if v16 > 65535.0 { u16::MAX } else { v16 as u16 };
            to_linear_12[i] = (f64::from(f) * 2048.0).clamp(0.0, 3071.0) as u16;
            let v8 = f64::from(f) * 255.0 + 0.5;
            to_linear_8[i] = if v8 > 255.0 { u8::MAX } else { v8 as u8 };
        }
        to_linear_f[TSIZE] = to_linear_f[TSIZE - 1];

        let mut from_8 = [0_u16; 256];
        fill_midpoint_table(&mut from_8, 1.0 / 255.0, &to_linear_f);

        let mut from_14 = [0_u16; 16384];
        fill_midpoint_table(&mut from_14, 1.0 / 16383.0, &to_linear_f);

        let mut from_lt2 = vec![0_u16; FLTSIZE];
        fill_midpoint_table(&mut from_lt2, lin_step, &to_linear_f);

        PixarLogTables {
            lin_step,
            to_linear_f,
            to_linear_16,
            to_linear_12,
            to_linear_8,
            from_8,
            from_14,
            from_lt2,
        }
    })
}

fn pixar_err(msg: impl Into<String>) -> TiffError {
    TiffError::Codec {
        scheme: COMPRESSION_PIXARLOG,
        message: msg.into(),
    }
}

fn map_zlib_err(err: TiffError) -> TiffError {
    match err {
        TiffError::Codec { message, .. } => TiffError::Codec {
            scheme: COMPRESSION_PIXARLOG,
            message,
        },
        other => other,
    }
}

#[inline]
fn write_u16(dst: &mut [u8], val: u16, be: bool) {
    let b = if be {
        val.to_be_bytes()
    } else {
        val.to_le_bytes()
    };
    dst[..2].copy_from_slice(&b);
}

#[inline]
fn read_u16(src: &[u8], be: bool) -> u16 {
    let arr = [src[0], src[1]];
    if be {
        u16::from_be_bytes(arr)
    } else {
        u16::from_le_bytes(arr)
    }
}

#[inline]
fn write_f32(dst: &mut [u8], val: f32, be: bool) {
    let b = if be {
        val.to_bits().to_be_bytes()
    } else {
        val.to_bits().to_le_bytes()
    };
    dst[..4].copy_from_slice(&b);
}

#[inline]
fn read_f32(src: &[u8], be: bool) -> f32 {
    let arr = [src[0], src[1], src[2], src[3]];
    f32::from_bits(if be {
        u32::from_be_bytes(arr)
    } else {
        u32::from_le_bytes(arr)
    })
}

#[inline]
fn checked_mul_err(a: usize, b: usize) -> TiffResult<usize> {
    a.checked_mul(b)
        .ok_or_else(|| pixar_err("PixarLog byte size overflow"))
}

fn validate_dims(
    width: u32,
    rows: u32,
    stride: u16,
    bps_out: usize,
) -> TiffResult<(usize, isize, usize)> {
    if width == 0 || stride == 0 {
        return Err(pixar_err("PixarLog width and stride must be non-zero"));
    }
    let row_samples = checked_mul_err(width as usize, usize::from(stride))?;
    let total_samples = checked_mul_err(row_samples, rows as usize)?;
    let user_bytes = checked_mul_err(total_samples, bps_out)?;
    let raw_bytes = checked_mul_err(total_samples, 2)?;
    let raw_ssize =
        isize::try_from(raw_bytes).map_err(|_| pixar_err("PixarLog byte size overflow"))?;
    Ok((row_samples, raw_ssize, user_bytes))
}

/// Persistent zlib compressor/decompressor state for `COMPRESSION_PIXARLOG`, avoiding repeated
/// `deflateInit_`/`inflateInit_` allocations across strips or tiles.
#[derive(Default)]
pub struct PixarLogState {
    encoder: Option<(i32, DeflateEncoder)>,
    decoder: Option<InflateDecoder>,
}

impl fmt::Debug for PixarLogState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PixarLogState")
            .field("has_encoder", &self.encoder.is_some())
            .field("has_decoder", &self.decoder.is_some())
            .finish()
    }
}

impl PixarLogState {
    /// Creates an empty reusable [`PixarLogState`].
    pub const fn new() -> Self {
        Self {
            encoder: None,
            decoder: None,
        }
    }

    fn decompress_into(
        &mut self,
        input: &[u8],
        raw_buf: &mut [u8],
        max_ratio: u64,
    ) -> TiffResult<usize> {
        let dec = match &mut self.decoder {
            Some(dec) => {
                dec.reset().map_err(map_zlib_err)?;
                dec
            }
            None => self.decoder.insert(InflateDecoder::new().map_err(map_zlib_err)?),
        };
        dec.decompress_bounded(input, raw_buf, max_ratio)
            .map_err(map_zlib_err)
    }

    fn compress_from(
        &mut self,
        raw_buf: &[u8],
        zip_quality: i32,
        out: &mut Vec<u8>,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        let enc = match &mut self.encoder {
            Some((lvl, enc)) if *lvl == zip_quality => {
                enc.reset().map_err(map_zlib_err)?;
                enc
            }
            slot => {
                let fresh = DeflateEncoder::new(zip_quality).map_err(map_zlib_err)?;
                &mut slot.insert((zip_quality, fresh)).1
            }
        };
        enc.compress_into(raw_buf, out, tracker)
            .map_err(map_zlib_err)
    }

    /// Decodes `rows` scanlines (`width * stride` samples) of `COMPRESSION_PIXARLOG` using
    /// `file_is_big_endian` for the 16-bit compressed log words in the TIFF file, returning total
    /// bytes written to `out`.
    #[allow(clippy::too_many_arguments)]
    pub fn decode_with_endian(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        width: u32,
        rows: u32,
        stride: u16,
        cfg: &PixarLogConfig,
        file_is_big_endian: bool,
        tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        let bps = cfg.data_fmt.bytes_per_sample();
        let (row_samples, raw_bytes_ssize, user_bytes) = validate_dims(width, rows, stride, bps)?;
        if rows == 0 {
            return Ok(0);
        }
        if out.len() < user_bytes {
            return Err(pixar_err(format!(
                "PixarLog output buffer too small: need {user_bytes} bytes, got {}",
                out.len()
            )));
        }
        let raw_bytes_usize = raw_bytes_ssize as usize;

        CompressionBombGuard::new(cfg.max_ratio, 0)
            .check_output(input.len(), raw_bytes_usize as u64)?;

        let mut raw_buf = tracker.alloc_bytes(raw_bytes_ssize, "decode_pixarlog")?;
        let n_decomp = match self.decompress_into(input, &mut raw_buf, cfg.max_ratio) {
            Ok(n) => n,
            Err(e) => {
                tracker.free_vec_bytes(raw_buf);
                return Err(e);
            }
        };
        if n_decomp < raw_bytes_usize {
            tracker.free_vec_bytes(raw_buf);
            return Err(pixar_err(format!(
                "PixarLog truncated zlib payload: got {n_decomp} bytes, expected {raw_bytes_usize}"
            )));
        }

        let lut = tables();
        let s = usize::from(stride);
        let be = cfg.big_endian;

        for row_idx in 0..(rows as usize) {
            let base_sample = row_idx * row_samples;
            // Swab compressed 16-bit words from file endianness and accumulate modulo-2048
            // horizontal differences in place in native byte order.
            for i in 0..row_samples {
                let idx = (base_sample + i) * 2;
                let mut val = read_u16(&raw_buf[idx..idx + 2], file_is_big_endian) & 0x7ff;
                if i >= s {
                    let prev_idx = (base_sample + i - s) * 2;
                    let prev = u16::from_ne_bytes([raw_buf[prev_idx], raw_buf[prev_idx + 1]]);
                    val = val.wrapping_add(prev) & 0x7ff;
                }
                let ne = val.to_ne_bytes();
                raw_buf[idx] = ne[0];
                raw_buf[idx + 1] = ne[1];

                let code = usize::from(val);
                let dst = &mut out[(base_sample + i) * bps..(base_sample + i + 1) * bps];
                match cfg.data_fmt {
                    PixarLogDataFmt::Bit8 | PixarLogDataFmt::Bit8Abgr => {
                        dst[0] = lut.to_linear_8[code];
                    }
                    PixarLogDataFmt::Bit11Log => write_u16(dst, val, be),
                    PixarLogDataFmt::Bit12Picio => write_u16(dst, lut.to_linear_12[code], be),
                    PixarLogDataFmt::Bit16 => write_u16(dst, lut.to_linear_16[code], be),
                    PixarLogDataFmt::Float => write_f32(dst, lut.to_linear_f[code], be),
                }
            }

            if cfg.data_fmt == PixarLogDataFmt::Bit8Abgr && s >= 3 {
                let row_out = &mut out[base_sample * bps..(base_sample + row_samples) * bps];
                for px in row_out.chunks_exact_mut(s) {
                    px.reverse();
                }
            }
        }

        tracker.free_vec_bytes(raw_buf);
        Ok(user_bytes)
    }

    /// Encodes `rows` scanlines (`width * stride` samples) of `COMPRESSION_PIXARLOG` using
    /// `file_is_big_endian` for the 16-bit compressed log words in the TIFF file.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_with_endian(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        width: u32,
        rows: u32,
        stride: u16,
        cfg: &PixarLogConfig,
        file_is_big_endian: bool,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        let bps = cfg.data_fmt.bytes_per_sample();
        let (row_samples, raw_bytes_ssize, user_bytes) = validate_dims(width, rows, stride, bps)?;
        if rows == 0 {
            return Ok(());
        }
        if input.len() < user_bytes {
            return Err(pixar_err(format!(
                "PixarLog input buffer too small: need {user_bytes} bytes, got {}",
                input.len()
            )));
        }

        let mut raw_buf = tracker.alloc_bytes(raw_bytes_ssize, "encode_pixarlog")?;
        let lut = tables();
        let s = usize::from(stride);
        let be = cfg.big_endian;

        for row_idx in 0..(rows as usize) {
            let base_sample = row_idx * row_samples;
            for i in 0..row_samples {
                let mapped_i = if cfg.data_fmt == PixarLogDataFmt::Bit8Abgr && s >= 3 {
                    let px_base = (i / s) * s;
                    let chan = i % s;
                    px_base + (s - 1 - chan)
                } else {
                    i
                };
                let src =
                    &input[(base_sample + mapped_i) * bps..(base_sample + mapped_i + 1) * bps];
                let log_val = match cfg.data_fmt {
                    PixarLogDataFmt::Bit8 | PixarLogDataFmt::Bit8Abgr => {
                        lut.from_8[usize::from(src[0])]
                    }
                    PixarLogDataFmt::Bit11Log => read_u16(src, be) & 0x7ff,
                    PixarLogDataFmt::Bit12Picio => {
                        encode_float_sample(f64::from(read_u16(src, be)) / 2048.0, lut)
                    }
                    PixarLogDataFmt::Bit16 => lut.from_14[usize::from(read_u16(src, be) >> 2)],
                    PixarLogDataFmt::Float => encode_float_sample(f64::from(read_f32(src, be)), lut),
                };
                let ne = log_val.to_ne_bytes();
                let idx = (base_sample + i) * 2;
                raw_buf[idx] = ne[0];
                raw_buf[idx + 1] = ne[1];
            }

            // Apply horizontal modulo-2048 differencing backwards and write in file byte order.
            for i in (0..row_samples).rev() {
                let idx = (base_sample + i) * 2;
                let cur = u16::from_ne_bytes([raw_buf[idx], raw_buf[idx + 1]]);
                let val = if i >= s {
                    let prev_idx = (base_sample + i - s) * 2;
                    let prev = u16::from_ne_bytes([raw_buf[prev_idx], raw_buf[prev_idx + 1]]);
                    cur.wrapping_sub(prev) & 0x7ff
                } else {
                    cur
                };
                write_u16(&mut raw_buf[idx..idx + 2], val, file_is_big_endian);
            }
        }

        let zres = self.compress_from(&raw_buf, cfg.zip_quality, out, tracker);
        tracker.free_vec_bytes(raw_buf);
        zres
    }
}

/// Decodes `rows` scanlines (`width * stride` samples) of `COMPRESSION_PIXARLOG` with explicit
/// `file_is_big_endian` byte order for compressed 16-bit log words, returning total bytes written.
#[allow(clippy::too_many_arguments)]
pub fn decode_pixarlog_with_endian(
    input: &[u8],
    out: &mut [u8],
    width: u32,
    rows: u32,
    stride: u16,
    cfg: &PixarLogConfig,
    file_is_big_endian: bool,
    tracker: &mut AllocTracker,
) -> TiffResult<usize> {
    let mut state = PixarLogState::new();
    state.decode_with_endian(
        input,
        out,
        width,
        rows,
        stride,
        cfg,
        file_is_big_endian,
        tracker,
    )
}

/// Decodes `rows` scanlines (`width * stride` samples) of `COMPRESSION_PIXARLOG` into `out`
/// assuming host endianness for compressed 16-bit log words, returning total bytes written.
pub fn decode_pixarlog(
    input: &[u8],
    out: &mut [u8],
    width: u32,
    rows: u32,
    stride: u16,
    cfg: &PixarLogConfig,
    tracker: &mut AllocTracker,
) -> TiffResult<usize> {
    decode_pixarlog_with_endian(
        input,
        out,
        width,
        rows,
        stride,
        cfg,
        cfg!(target_endian = "big"),
        tracker,
    )
}

/// Encodes `rows` scanlines (`width * stride` samples) using `COMPRESSION_PIXARLOG` with explicit
/// `file_is_big_endian` byte order for compressed 16-bit log words, appending onto `out`.
#[allow(clippy::too_many_arguments)]
pub fn encode_pixarlog_with_endian(
    input: &[u8],
    out: &mut Vec<u8>,
    width: u32,
    rows: u32,
    stride: u16,
    cfg: &PixarLogConfig,
    file_is_big_endian: bool,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    let mut state = PixarLogState::new();
    state.encode_with_endian(
        input,
        out,
        width,
        rows,
        stride,
        cfg,
        file_is_big_endian,
        tracker,
    )
}

/// Encodes `rows` scanlines (`width * stride` samples) using `COMPRESSION_PIXARLOG` assuming host
/// endianness for compressed 16-bit log words, appending onto `out`.
pub fn encode_pixarlog(
    input: &[u8],
    out: &mut Vec<u8>,
    width: u32,
    rows: u32,
    stride: u16,
    cfg: &PixarLogConfig,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    encode_pixarlog_with_endian(
        input,
        out,
        width,
        rows,
        stride,
        cfg,
        cfg!(target_endian = "big"),
        tracker,
    )
}

/// [`CompressionCodec`] implementation wrapping Pixar companded 11-bit logarithmic compression
/// (`COMPRESSION_PIXARLOG = 32909`).
#[derive(Debug)]
pub struct PixarLogCodec {
    config: PixarLogConfig,
    state: PixarLogState,
    data_fmt_explicit: bool,
    predictor_explicit: bool,
    inferred_data_fmt: Option<PixarLogDataFmt>,
    fixup_applied: bool,
}

impl Default for PixarLogCodec {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for PixarLogCodec {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            state: PixarLogState::new(),
            data_fmt_explicit: self.data_fmt_explicit,
            predictor_explicit: self.predictor_explicit,
            inferred_data_fmt: self.inferred_data_fmt,
            fixup_applied: self.fixup_applied,
        }
    }
}

impl PixarLogCodec {
    /// Creates a [`PixarLogCodec`] configured for host endianness.
    pub fn new() -> Self {
        Self {
            config: PixarLogConfig::new().with_big_endian(host_is_big_endian()),
            state: PixarLogState::new(),
            data_fmt_explicit: false,
            predictor_explicit: false,
            inferred_data_fmt: None,
            fixup_applied: false,
        }
    }

    /// Returns a shared reference to the underlying [`PixarLogConfig`].
    pub const fn config(&self) -> &PixarLogConfig {
        &self.config
    }

    fn infer_data_fmt_from_dir(dir: &CodecDirSnapshot) -> TiffResult<PixarLogDataFmt> {
        match (dir.bits_per_sample, dir.sample_format) {
            (32, SAMPLEFORMAT_IEEEFP) => Ok(PixarLogDataFmt::Float),
            (16, SAMPLEFORMAT_UINT | SAMPLEFORMAT_INT) => Ok(PixarLogDataFmt::Bit16),
            (12, SAMPLEFORMAT_UINT | SAMPLEFORMAT_INT) => Ok(PixarLogDataFmt::Bit12Picio),
            (11, _) => Ok(PixarLogDataFmt::Bit11Log),
            (8, SAMPLEFORMAT_UINT | SAMPLEFORMAT_INT) => Ok(PixarLogDataFmt::Bit8),
            _ => Err(pixar_err(format!(
                "Cannot infer PixarLog data format for BitsPerSample={}, SampleFormat={}",
                dir.bits_per_sample, dir.sample_format
            ))),
        }
    }

    const fn data_fmt_tags(fmt: PixarLogDataFmt) -> (u16, u16) {
        match fmt {
            PixarLogDataFmt::Bit8 | PixarLogDataFmt::Bit8Abgr => (8, SAMPLEFORMAT_UINT),
            PixarLogDataFmt::Bit11Log => (11, SAMPLEFORMAT_UINT),
            PixarLogDataFmt::Bit12Picio => (12, SAMPLEFORMAT_UINT),
            PixarLogDataFmt::Bit16 => (16, SAMPLEFORMAT_UINT),
            PixarLogDataFmt::Float => (32, SAMPLEFORMAT_IEEEFP),
        }
    }

    fn effective_data_fmt(&self, dir: &CodecDirSnapshot) -> TiffResult<PixarLogDataFmt> {
        if self.data_fmt_explicit {
            Ok(self.config.data_fmt)
        } else if !dir.read_mode && self.fixup_applied {
            Ok(self.inferred_data_fmt.unwrap_or(self.config.data_fmt))
        } else {
            Self::infer_data_fmt_from_dir(dir)
        }
    }

    fn validate_dir(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        if !self.predictor_explicit {
            if !matches!(dir.predictor, PREDICTOR_NONE | PREDICTOR_HORIZONTAL) {
                return Err(pixar_err(format!(
                    "Unsupported PixarLog Predictor {} (expected 1 or 2)",
                    dir.predictor
                )));
            }
            self.config.predictor = dir.predictor;
        }
        let fmt = self.effective_data_fmt(dir)?;
        self.config.data_fmt = fmt;
        if !self.data_fmt_explicit && !dir.read_mode && !self.fixup_applied {
            self.inferred_data_fmt = Some(fmt);
        }
        Ok(())
    }
}

impl CompressionCodec for PixarLogCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_PIXARLOG
    }

    fn name(&self) -> &str {
        "PixarLog"
    }

    fn supports_predictor(&self) -> bool {
        true
    }

    fn native_endian_user_buf(&self) -> bool {
        true
    }

    fn set_max_ratio(&mut self, max_ratio: u64) {
        self.config.max_ratio = max_ratio;
    }

    fn user_layout(
        &self,
        dir: &CodecDirSnapshot,
        width: u32,
        rows: u32,
        _is_encode: bool,
    ) -> TiffResult<Option<UserChunkLayout>> {
        let fmt = self.effective_data_fmt(dir)?;
        let stride = if dir.planar_config == PLANARCONFIG_SEPARATE || dir.samples_per_pixel == 0 {
            1_usize
        } else {
            usize::from(dir.samples_per_pixel)
        };
        let row_samples = checked_mul_err(width as usize, stride)?;
        let row_bytes = checked_mul_err(row_samples, fmt.bytes_per_sample())?;
        let expected_decoded_bytes = checked_mul_err(row_bytes, rows as usize)?;
        let (bits_per_sample, sample_format) = Self::data_fmt_tags(fmt);
        Ok(Some(UserChunkLayout {
            row_bytes: row_bytes as u64,
            expected_decoded_bytes,
            bits_per_sample,
            sample_format,
        }))
    }

    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        codec_fields_for_scheme(COMPRESSION_PIXARLOG)
    }

    fn linked_dir_fields(&self, tag: u32, dir: &CodecDirSnapshot) -> Vec<(u32, TagValue)> {
        if tag != TIFFTAG_PIXARLOGDATAFMT {
            return Vec::new();
        }
        let (bps, sf) = Self::data_fmt_tags(self.config.data_fmt);
        let mut fields = Vec::new();
        if bps != dir.bits_per_sample {
            fields.push((TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![bps])));
        }
        if sf != dir.sample_format {
            fields.push((TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![sf])));
        }
        fields
    }

    fn setup_decode(
        &mut self,
        dir: &CodecDirSnapshot,
        _io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        self.validate_dir(dir)
    }

    fn setup_encode(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.validate_dir(dir)
    }

    fn fixup_tags(
        &mut self,
        dir: &mut CodecDirSnapshot,
        _io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        if !dir.read_mode {
            // Match upstream LibTIFF `tif_pixarlog.c`: IFD stores 8-bit uint representation.
            if !self.data_fmt_explicit && !self.fixup_applied {
                self.inferred_data_fmt = Some(Self::infer_data_fmt_from_dir(dir)?);
                if let Some(fmt) = self.inferred_data_fmt {
                    self.config.data_fmt = fmt;
                }
            }
            dir.bits_per_sample = 8;
            dir.sample_format = SAMPLEFORMAT_UINT;
            self.fixup_applied = true;
        }
        Ok(())
    }

    fn pre_decode(&mut self, _sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.validate_dir(dir)
    }

    fn pre_encode(&mut self, _sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.validate_dir(dir)
    }

    fn vset_field(&mut self, tag: u32, val: CodecFieldVal) -> TiffResult<bool> {
        match tag {
            TIFFTAG_PIXARLOGDATAFMT => apply_tracked_field(
                &mut self.data_fmt_explicit,
                self.config.vset_field(tag, &val),
            ),
            TIFFTAG_ZIPQUALITY | TIFFTAG_PIXARLOGQUALITY => self.config.vset_field(tag, &val),
            TIFFTAG_PREDICTOR => {
                let norm = match val {
                    CodecFieldVal::U32(v) => {
                        let v16 = u16::try_from(v).map_err(|_| TiffError::InvalidTagValue {
                            tag,
                            message: format!("Predictor value {v} out of u16 range"),
                        })?;
                        CodecFieldVal::U16(v16)
                    }
                    other => other,
                };
                apply_tracked_field(
                    &mut self.predictor_explicit,
                    self.config.vset_field(tag, &norm),
                )
            }
            _ => Ok(false),
        }
    }

    fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        match tag {
            TIFFTAG_PREDICTOR if !self.predictor_explicit => None,
            _ => self.config.vget_field(tag),
        }
    }

    fn cleanup(&mut self) {
        self.config = PixarLogConfig::new().with_big_endian(host_is_big_endian());
        self.state = PixarLogState::new();
        self.data_fmt_explicit = false;
        self.predictor_explicit = false;
        self.inferred_data_fmt = None;
        self.fixup_applied = false;
    }

    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        check_out_capacity(
            COMPRESSION_PIXARLOG,
            self.name(),
            out.len(),
            chunk.expected_decoded_bytes,
        )?;
        let stride = chunk.effective_stride() as u16;
        self.state.decode_with_endian(
            input,
            out,
            chunk.width,
            chunk.rows,
            stride,
            &self.config,
            chunk.is_big_endian,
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
        let stride = chunk.effective_stride() as u16;
        self.state.encode_with_endian(
            input,
            out,
            chunk.width,
            chunk.rows,
            stride,
            &self.config,
            chunk.is_big_endian,
            tracker,
        )
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}
