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

//! SGI LogL / LogLuv 32-bit RLE (`COMPRESSION_SGILOG = 34676`) and 24-bit packed
//! (`COMPRESSION_SGILOG24 = 34677`) codecs matching upstream LibTIFF `tif_luv.c`.

#![deny(unsafe_code)]

use tiff_core::alloc::AllocTracker;
use tiff_core::color::{
    linear_to_rgb24_byte, logl10_from_y, logl10_to_y, logl16_from_y, logl16_to_y,
    logluv24_from_xyz, logluv24_to_xyz, logluv32_from_xyz, logluv32_to_xyz, uv_decode, uv_encode,
    xyz_to_rgb24, SGILOGENCODE_NODITHER, SGILOGENCODE_RANDITHER, UVSCALE, U_NEU, V_NEU,
};
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::{
    COMPRESSION_SGILOG, COMPRESSION_SGILOG24, PHOTOMETRIC_LOGL, PHOTOMETRIC_LOGLUV,
    SGILOGDATAFMT_16BIT, SGILOGDATAFMT_8BIT, SGILOGDATAFMT_FLOAT, SGILOGDATAFMT_RAW,
    TIFFTAG_SGILOGDATAFMT, TIFFTAG_SGILOGENCODE,
};
use tiff_io::codec_hooks::CodecFieldVal;

#[cfg(test)]
#[path = "logluv_tests.rs"]
mod logluv_tests;

/// User-facing sample data format controlled by `TIFFTAG_SGILOGDATAFMT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SgiLogDataFmt {
    /// 32-bit IEEE float CIE XYZ (3 floats for LogLuv, 1 float Y for LogL).
    Float,
    /// 16-bit integer samples (`[L16, u16, v16]` for LogLuv, `[L16]` for LogL).
    Bit16,
    /// Uninterpreted packed 32-bit LogLuv32 / 24-bit LogLuv24 words (`u32`).
    Raw,
    /// 8-bit gamma-2.0 display RGB (`[R, G, B]` for LogLuv) or luminance (`[Y]` for LogL).
    Bit8,
}

impl SgiLogDataFmt {
    /// Parses a `SGILOGDATAFMT_*` integer constant.
    pub fn from_i32(value: i32, scheme: u16) -> TiffResult<Self> {
        match value {
            SGILOGDATAFMT_FLOAT => Ok(Self::Float),
            SGILOGDATAFMT_16BIT => Ok(Self::Bit16),
            SGILOGDATAFMT_RAW => Ok(Self::Raw),
            SGILOGDATAFMT_8BIT => Ok(Self::Bit8),
            _ => Err(TiffError::Codec {
                scheme,
                message: format!("unsupported SGILogDataFmt value {value}"),
            }),
        }
    }

    /// Returns the raw `SGILOGDATAFMT_*` constant.
    pub const fn as_i32(self) -> i32 {
        match self {
            Self::Float => SGILOGDATAFMT_FLOAT,
            Self::Bit16 => SGILOGDATAFMT_16BIT,
            Self::Raw => SGILOGDATAFMT_RAW,
            Self::Bit8 => SGILOGDATAFMT_8BIT,
        }
    }
}

/// Dither control for SGI LogL/LogLuv encoding (`TIFFTAG_SGILOGENCODE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SgiLogEncodeMode {
    /// Deterministic truncation without dithering (`SGILOGENCODE_NODITHER`).
    NoDither,
    /// Randomized dithering (`SGILOGENCODE_RANDITHER`).
    RanDither,
}

impl SgiLogEncodeMode {
    /// Parses a `SGILOGENCODE_*` integer constant.
    pub fn from_i32(value: i32, scheme: u16) -> TiffResult<Self> {
        match value {
            SGILOGENCODE_NODITHER => Ok(Self::NoDither),
            SGILOGENCODE_RANDITHER => Ok(Self::RanDither),
            _ => Err(TiffError::Codec {
                scheme,
                message: format!("unsupported SGILogEncode value {value}"),
            }),
        }
    }

    /// Returns the raw `SGILOGENCODE_*` constant.
    pub const fn as_i32(self) -> i32 {
        match self {
            Self::NoDither => SGILOGENCODE_NODITHER,
            Self::RanDither => SGILOGENCODE_RANDITHER,
        }
    }
}

/// Configuration state for `COMPRESSION_SGILOG` and `COMPRESSION_SGILOG24`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SgiLogConfig {
    /// Compression scheme (`COMPRESSION_SGILOG` or `COMPRESSION_SGILOG24`).
    pub scheme: u16,
    /// Photometric interpretation (`PHOTOMETRIC_LOGL` or `PHOTOMETRIC_LOGLUV`).
    pub photometric: u16,
    /// Caller sample representation (`TIFFTAG_SGILOGDATAFMT`).
    pub data_fmt: SgiLogDataFmt,
    /// Dithering control (`TIFFTAG_SGILOGENCODE`).
    pub encode_mode: SgiLogEncodeMode,
    /// Byte order for multi-byte caller buffers (`FLOAT`, `16BIT`, `RAW`).
    pub big_endian: bool,
}

impl SgiLogConfig {
    /// Creates a default [`SgiLogConfig`] (`SGILOGDATAFMT_FLOAT`, `SGILOGENCODE_NODITHER`,
    /// native little-endian output).
    pub const fn new(scheme: u16, photometric: u16) -> Self {
        Self {
            scheme,
            photometric,
            data_fmt: SgiLogDataFmt::Float,
            encode_mode: SgiLogEncodeMode::NoDither,
            big_endian: false,
        }
    }

    /// Builder setter for [`Self::data_fmt`].
    pub const fn with_data_fmt(mut self, data_fmt: SgiLogDataFmt) -> Self {
        self.data_fmt = data_fmt;
        self
    }

    /// Builder setter for [`Self::encode_mode`].
    pub const fn with_encode_mode(mut self, encode_mode: SgiLogEncodeMode) -> Self {
        self.encode_mode = encode_mode;
        self
    }

    /// Builder setter for [`Self::big_endian`].
    pub const fn with_big_endian(mut self, big_endian: bool) -> Self {
        self.big_endian = big_endian;
        self
    }

    /// Handles `TIFFTAG_SGILOGDATAFMT` and `TIFFTAG_SGILOGENCODE` pseudo-tag updates.
    pub fn vset_field(&mut self, tag: u32, val: &CodecFieldVal) -> TiffResult<bool> {
        match tag {
            TIFFTAG_SGILOGDATAFMT => {
                let raw = val.as_i32().ok_or_else(|| {
                    logluv_err(self.scheme, "SGILogDataFmt requires integer value")
                })?;
                self.data_fmt = SgiLogDataFmt::from_i32(raw, self.scheme)?;
                Ok(true)
            }
            TIFFTAG_SGILOGENCODE => {
                let raw = val.as_i32().ok_or_else(|| {
                    logluv_err(self.scheme, "SGILogEncode requires integer value")
                })?;
                self.encode_mode = SgiLogEncodeMode::from_i32(raw, self.scheme)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Retrieves `TIFFTAG_SGILOGDATAFMT` or `TIFFTAG_SGILOGENCODE`.
    pub fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        match tag {
            TIFFTAG_SGILOGDATAFMT => Some(CodecFieldVal::I32(self.data_fmt.as_i32())),
            TIFFTAG_SGILOGENCODE => Some(CodecFieldVal::I32(self.encode_mode.as_i32())),
            _ => None,
        }
    }

    /// Validates `(scheme, photometric, data_fmt)` and returns user buffer bytes per pixel.
    pub fn user_bytes_per_pixel(&self, is_encode: bool) -> TiffResult<usize> {
        if !matches!(self.scheme, COMPRESSION_SGILOG | COMPRESSION_SGILOG24) {
            return Err(logluv_err(
                self.scheme,
                format!("unsupported SGILog scheme {}", self.scheme),
            ));
        }
        if is_encode && self.data_fmt == SgiLogDataFmt::Bit8 {
            return Err(logluv_err(
                self.scheme,
                "SGILOGDATAFMT_8BIT is decode-only in SGILog",
            ));
        }
        match (self.scheme, self.photometric, self.data_fmt) {
            (COMPRESSION_SGILOG, PHOTOMETRIC_LOGL, SgiLogDataFmt::Float) => Ok(4),
            (COMPRESSION_SGILOG, PHOTOMETRIC_LOGL, SgiLogDataFmt::Bit16) => Ok(2),
            (COMPRESSION_SGILOG, PHOTOMETRIC_LOGL, SgiLogDataFmt::Bit8) => Ok(1),
            (COMPRESSION_SGILOG, PHOTOMETRIC_LOGL, SgiLogDataFmt::Raw) => Err(logluv_err(
                self.scheme,
                "SGILOGDATAFMT_RAW is not supported for PHOTOMETRIC_LOGL",
            )),
            (COMPRESSION_SGILOG24, PHOTOMETRIC_LOGL, _) => Err(logluv_err(
                self.scheme,
                "PHOTOMETRIC_LOGL requires COMPRESSION_SGILOG (not SGILOG24)",
            )),
            (_, PHOTOMETRIC_LOGLUV, SgiLogDataFmt::Float) => Ok(12),
            (_, PHOTOMETRIC_LOGLUV, SgiLogDataFmt::Bit16) => Ok(6),
            (_, PHOTOMETRIC_LOGLUV, SgiLogDataFmt::Raw) => Ok(4),
            (_, PHOTOMETRIC_LOGLUV, SgiLogDataFmt::Bit8) => Ok(3),
            _ => Err(logluv_err(
                self.scheme,
                format!("unsupported SGILog photometric {}", self.photometric),
            )),
        }
    }
}

fn logluv_err(scheme: u16, msg: impl Into<String>) -> TiffError {
    TiffError::Codec {
        scheme,
        message: msg.into(),
    }
}

#[inline]
fn write_u16(dst: &mut [u8], val: u16, be: bool) {
    let bytes = if be {
        val.to_be_bytes()
    } else {
        val.to_le_bytes()
    };
    dst[..2].copy_from_slice(&bytes);
}

#[inline]
fn read_i16(src: &[u8], be: bool) -> i16 {
    let arr = [src[0], src[1]];
    if be {
        i16::from_be_bytes(arr)
    } else {
        i16::from_le_bytes(arr)
    }
}

#[inline]
fn write_u32(dst: &mut [u8], val: u32, be: bool) {
    let bytes = if be {
        val.to_be_bytes()
    } else {
        val.to_le_bytes()
    };
    dst[..4].copy_from_slice(&bytes);
}

#[inline]
fn read_u32(src: &[u8], be: bool) -> u32 {
    let arr = [src[0], src[1], src[2], src[3]];
    if be {
        u32::from_be_bytes(arr)
    } else {
        u32::from_le_bytes(arr)
    }
}

#[inline]
fn write_f32(dst: &mut [u8], val: f32, be: bool) {
    write_u32(dst, val.to_bits(), be);
}

#[inline]
fn read_f32(src: &[u8], be: bool) -> f32 {
    f32::from_bits(read_u32(src, be))
}

fn decode_rle_channel(
    input: &[u8],
    pos: &mut usize,
    out: &mut [u8],
    scheme: u16,
) -> TiffResult<()> {
    let mut out_pos = 0_usize;
    while out_pos < out.len() {
        let code = *input
            .get(*pos)
            .ok_or_else(|| logluv_err(scheme, "SGILog RLE truncated input"))?;
        *pos += 1;
        if code < 128 {
            if code == 0 {
                return Err(logluv_err(scheme, "SGILog RLE invalid zero literal count"));
            }
            let count = usize::from(code);
            let end = out_pos + count;
            if end > out.len() {
                return Err(logluv_err(scheme, "SGILog RLE literal overrun"));
            }
            if input.len() - *pos < count {
                return Err(logluv_err(scheme, "SGILog RLE truncated literal payload"));
            }
            out[out_pos..end].copy_from_slice(&input[*pos..*pos + count]);
            *pos += count;
            out_pos = end;
        } else {
            let count = usize::from(code) - 126;
            let end = out_pos + count;
            if end > out.len() {
                return Err(logluv_err(scheme, "SGILog RLE repeat overrun"));
            }
            let val = *input
                .get(*pos)
                .ok_or_else(|| logluv_err(scheme, "SGILog RLE truncated repeat value"))?;
            *pos += 1;
            out[out_pos..end].fill(val);
            out_pos = end;
        }
    }
    Ok(())
}

fn encode_rle_channel(
    chan: &[u8],
    out: &mut Vec<u8>,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    const MOD: &str = "encode_sgilog_rle";
    let mut i = 0_usize;
    while i < chan.len() {
        // Match upstream `LogLuvEncode32`: emit repeat run only when >= 3 identical bytes
        // (max 129 -> code 255).
        let mut run = 1_usize;
        let first = chan[i];
        while i + run < chan.len() && run < 129 && chan[i + run] == first {
            run += 1;
        }
        if run >= 3 {
            tracker.try_reserve_vec(out, 2, MOD)?;
            out.push((126 + run) as u8);
            out.push(first);
            i += run;
            continue;
        }

        // Accumulate literal bytes up to 127 until a run of >= 3 starts.
        let lit_start = i;
        i += 1;
        while i < chan.len() && (i - lit_start) < 127 {
            if i + 2 < chan.len() && chan[i] == chan[i + 1] && chan[i] == chan[i + 2] {
                break;
            }
            i += 1;
        }
        let lit_len = i - lit_start;
        tracker.try_reserve_vec(out, 1 + lit_len, MOD)?;
        out.push(lit_len as u8);
        out.extend_from_slice(&chan[lit_start..i]);
    }
    Ok(())
}

fn decode_logl_pixel(l16: u16, out: &mut [u8], cfg: &SgiLogConfig) {
    let y = logl16_to_y(i32::from(l16));
    match cfg.data_fmt {
        SgiLogDataFmt::Float => write_f32(out, y as f32, cfg.big_endian),
        SgiLogDataFmt::Bit16 => write_u16(out, l16, cfg.big_endian),
        SgiLogDataFmt::Bit8 | SgiLogDataFmt::Raw => out[0] = linear_to_rgb24_byte(y),
    }
}

fn decode_logluv32_pixel(raw: u32, out: &mut [u8], cfg: &SgiLogConfig) {
    match cfg.data_fmt {
        SgiLogDataFmt::Raw => write_u32(out, raw, cfg.big_endian),
        SgiLogDataFmt::Float => {
            let xyz = logluv32_to_xyz(raw);
            write_f32(&mut out[0..4], xyz[0], cfg.big_endian);
            write_f32(&mut out[4..8], xyz[1], cfg.big_endian);
            write_f32(&mut out[8..12], xyz[2], cfg.big_endian);
        }
        SgiLogDataFmt::Bit16 => {
            let l16 = ((raw >> 16) & 0xffff) as u16;
            let u = ((((raw >> 8) & 0xff) as f64) + 0.5) / UVSCALE;
            let v = (((raw & 0xff) as f64) + 0.5) / UVSCALE;
            write_u16(&mut out[0..2], l16, cfg.big_endian);
            write_u16(&mut out[2..4], (u * 32768.0).round() as i16 as u16, cfg.big_endian);
            write_u16(&mut out[4..6], (v * 32768.0).round() as i16 as u16, cfg.big_endian);
        }
        SgiLogDataFmt::Bit8 => {
            let rgb = xyz_to_rgb24(&logluv32_to_xyz(raw));
            out[0..3].copy_from_slice(&rgb);
        }
    }
}

fn decode_logluv24_pixel(raw24: u32, out: &mut [u8], cfg: &SgiLogConfig) {
    match cfg.data_fmt {
        SgiLogDataFmt::Raw => write_u32(out, raw24, cfg.big_endian),
        SgiLogDataFmt::Float => {
            let xyz = logluv24_to_xyz(raw24);
            write_f32(&mut out[0..4], xyz[0], cfg.big_endian);
            write_f32(&mut out[4..8], xyz[1], cfg.big_endian);
            write_f32(&mut out[8..12], xyz[2], cfg.big_endian);
        }
        SgiLogDataFmt::Bit16 => {
            let l10 = ((raw24 >> 14) & 0x3ff) as i32;
            let l16 = if l10 == 0 {
                0_u16
            } else {
                logl16_from_y(logl10_to_y(l10), SGILOGENCODE_NODITHER) as u16
            };
            let (u, v) = uv_decode((raw24 & 0x3fff) as i32).unwrap_or((U_NEU, V_NEU));
            write_u16(&mut out[0..2], l16, cfg.big_endian);
            write_u16(&mut out[2..4], (u * 32768.0).round() as i16 as u16, cfg.big_endian);
            write_u16(&mut out[4..6], (v * 32768.0).round() as i16 as u16, cfg.big_endian);
        }
        SgiLogDataFmt::Bit8 => {
            let rgb = xyz_to_rgb24(&logluv24_to_xyz(raw24));
            out[0..3].copy_from_slice(&rgb);
        }
    }
}

fn encode_logl_pixel(src: &[u8], cfg: &SgiLogConfig) -> u16 {
    let em = cfg.encode_mode.as_i32();
    if cfg.data_fmt == SgiLogDataFmt::Float {
        logl16_from_y(f64::from(read_f32(src, cfg.big_endian)), em) as u16
    } else {
        read_i16(src, cfg.big_endian) as u16
    }
}

fn encode_logluv32_pixel(src: &[u8], cfg: &SgiLogConfig) -> u32 {
    let em = cfg.encode_mode.as_i32();
    match cfg.data_fmt {
        SgiLogDataFmt::Raw => read_u32(src, cfg.big_endian),
        SgiLogDataFmt::Float => {
            let xyz = [
                read_f32(&src[0..4], cfg.big_endian),
                read_f32(&src[4..8], cfg.big_endian),
                read_f32(&src[8..12], cfg.big_endian),
            ];
            logluv32_from_xyz(&xyz, em)
        }
        SgiLogDataFmt::Bit16 | SgiLogDataFmt::Bit8 => {
            let l16 = read_i16(&src[0..2], cfg.big_endian) as u16 as u32;
            let u_s16 = read_i16(&src[2..4], cfg.big_endian);
            let v_s16 = read_i16(&src[4..6], cfg.big_endian);
            let u_code = (((f64::from(u_s16)) * (UVSCALE / 32768.0)).floor() as i32)
                .clamp(0, 255) as u32;
            let v_code = (((f64::from(v_s16)) * (UVSCALE / 32768.0)).floor() as i32)
                .clamp(0, 255) as u32;
            (l16 << 16) | (u_code << 8) | v_code
        }
    }
}

fn encode_logluv24_pixel(src: &[u8], cfg: &SgiLogConfig) -> u32 {
    let em = cfg.encode_mode.as_i32();
    match cfg.data_fmt {
        SgiLogDataFmt::Raw => read_u32(src, cfg.big_endian) & 0x00ff_ffff,
        SgiLogDataFmt::Float => {
            let xyz = [
                read_f32(&src[0..4], cfg.big_endian),
                read_f32(&src[4..8], cfg.big_endian),
                read_f32(&src[8..12], cfg.big_endian),
            ];
            logluv24_from_xyz(&xyz, em)
        }
        SgiLogDataFmt::Bit16 | SgiLogDataFmt::Bit8 => {
            let l16 = i32::from(read_i16(&src[0..2], cfg.big_endian) as u16);
            let u_s16 = read_i16(&src[2..4], cfg.big_endian);
            let v_s16 = read_i16(&src[4..6], cfg.big_endian);
            let l10 = logl10_from_y(logl16_to_y(l16), em) as u32;
            let uv = uv_encode(
                f64::from(u_s16) / 32768.0,
                f64::from(v_s16) / 32768.0,
                em,
            ) as u32;
            ((l10 & 0x3ff) << 14) | (uv & 0x3fff)
        }
    }
}

fn checked_pixel_dims(
    width: u32,
    rows: u32,
    bpp: usize,
    scheme: u16,
) -> TiffResult<(usize, usize, usize, usize)> {
    if width == 0 {
        return Err(logluv_err(scheme, "SGILog width must be non-zero"));
    }
    let w = width as usize;
    let row_bytes = w * bpp;
    let total_u128 = (row_bytes as u128) * u128::from(rows);
    let total_px = u128::from(width) * u128::from(rows);
    let needed24 = total_px * 3;
    if total_u128 > (usize::MAX as u128)
        || (scheme == COMPRESSION_SGILOG24 && needed24 > (usize::MAX as u128))
    {
        return Err(logluv_err(scheme, "SGILog byte size overflow"));
    }
    Ok((w, row_bytes, total_u128 as usize, needed24 as usize))
}

/// Decodes `rows` scanlines (`width` pixels per row) of `COMPRESSION_SGILOG` or
/// `COMPRESSION_SGILOG24` into `out`, returning total bytes written.
pub fn decode_sgilog(
    input: &[u8],
    out: &mut [u8],
    width: u32,
    rows: u32,
    cfg: &SgiLogConfig,
    tracker: &mut AllocTracker,
) -> TiffResult<usize> {
    let bpp = cfg.user_bytes_per_pixel(false)?;
    let (w, row_bytes, total_bytes, needed_in) = checked_pixel_dims(width, rows, bpp, cfg.scheme)?;
    if rows == 0 {
        return Ok(0);
    }
    if out.len() < total_bytes {
        return Err(logluv_err(
            cfg.scheme,
            format!(
                "SGILog output buffer too small: need {total_bytes} bytes, got {}",
                out.len()
            ),
        ));
    }

    if cfg.scheme == COMPRESSION_SGILOG24 {
        let total_pixels = w * (rows as usize);
        if input.len() < needed_in {
            return Err(logluv_err(
                cfg.scheme,
                format!(
                    "SGILog24 truncated input: need {needed_in} bytes, got {}",
                    input.len()
                ),
            ));
        }
        for i in 0..total_pixels {
            let raw24 = (u32::from(input[i * 3]) << 16)
                | (u32::from(input[i * 3 + 1]) << 8)
                | u32::from(input[i * 3 + 2]);
            let dst = &mut out[i * bpp..(i + 1) * bpp];
            decode_logluv24_pixel(raw24, dst, cfg);
        }
        return Ok(total_bytes);
    }

    let n_chans = if cfg.photometric == PHOTOMETRIC_LOGL {
        2_usize
    } else {
        4_usize
    };
    let mut chans = tracker.alloc_bytes((w * n_chans) as isize, "decode_sgilog")?;

    let res = (|| -> TiffResult<()> {
        let mut pos = 0_usize;
        for row in 0..(rows as usize) {
            for ch in 0..n_chans {
                let c_slice = &mut chans[ch * w..(ch + 1) * w];
                decode_rle_channel(input, &mut pos, c_slice, cfg.scheme)?;
            }
            let row_out = &mut out[row * row_bytes..(row + 1) * row_bytes];
            if n_chans == 2 {
                for x in 0..w {
                    let l16 = u16::from_be_bytes([chans[x], chans[w + x]]);
                    decode_logl_pixel(l16, &mut row_out[x * bpp..(x + 1) * bpp], cfg);
                }
            } else {
                for x in 0..w {
                    let raw32 = u32::from_be_bytes([
                        chans[x],
                        chans[w + x],
                        chans[2 * w + x],
                        chans[3 * w + x],
                    ]);
                    decode_logluv32_pixel(raw32, &mut row_out[x * bpp..(x + 1) * bpp], cfg);
                }
            }
        }
        Ok(())
    })();

    tracker.free_vec_bytes(chans);
    res.map(|()| total_bytes)
}

/// Encodes `rows` scanlines (`width` pixels per row) using `COMPRESSION_SGILOG` or
/// `COMPRESSION_SGILOG24`, appending compressed bytes onto `out`.
pub fn encode_sgilog(
    input: &[u8],
    out: &mut Vec<u8>,
    width: u32,
    rows: u32,
    cfg: &SgiLogConfig,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    const MOD: &str = "encode_sgilog";
    let bpp = cfg.user_bytes_per_pixel(true)?;
    let (w, row_bytes, total_bytes, needed_out) = checked_pixel_dims(width, rows, bpp, cfg.scheme)?;
    if rows == 0 {
        return Ok(());
    }
    if input.len() < total_bytes {
        return Err(logluv_err(
            cfg.scheme,
            format!(
                "SGILog input buffer too small: need {total_bytes} bytes, got {}",
                input.len()
            ),
        ));
    }

    if cfg.scheme == COMPRESSION_SGILOG24 {
        let total_pixels = w * (rows as usize);
        tracker.try_reserve_vec(out, needed_out, MOD)?;
        for i in 0..total_pixels {
            let v = encode_logluv24_pixel(&input[i * bpp..(i + 1) * bpp], cfg);
            out.push((v >> 16) as u8);
            out.push((v >> 8) as u8);
            out.push(v as u8);
        }
        return Ok(());
    }

    let n_chans = if cfg.photometric == PHOTOMETRIC_LOGL {
        2_usize
    } else {
        4_usize
    };
    let mut chans = tracker.alloc_bytes((w * n_chans) as isize, MOD)?;

    let res = (|| -> TiffResult<()> {
        for row in 0..(rows as usize) {
            let row_in = &input[row * row_bytes..(row + 1) * row_bytes];
            if n_chans == 2 {
                for x in 0..w {
                    let b = encode_logl_pixel(&row_in[x * bpp..(x + 1) * bpp], cfg).to_be_bytes();
                    chans[x] = b[0];
                    chans[w + x] = b[1];
                }
            } else {
                for x in 0..w {
                    let b =
                        encode_logluv32_pixel(&row_in[x * bpp..(x + 1) * bpp], cfg).to_be_bytes();
                    chans[x] = b[0];
                    chans[w + x] = b[1];
                    chans[2 * w + x] = b[2];
                    chans[3 * w + x] = b[3];
                }
            }
            for ch in 0..n_chans {
                encode_rle_channel(&chans[ch * w..(ch + 1) * w], out, tracker)?;
            }
        }
        Ok(())
    })();

    tracker.free_vec_bytes(chans);
    res
}
