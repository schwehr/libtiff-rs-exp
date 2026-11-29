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

//! Contiguous (`PLANARCONFIG_CONTIG`) RGBA pixel conversion kernels.

use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags;

use crate::types::{rgba_pack, AlphaKind, PutContext, PutRect, RgbaDecodeMode};

#[inline]
pub(crate) fn require_ref<'a, T: ?Sized>(opt: Option<&'a T>, msg: &'static str) -> TiffResult<&'a T> {
    opt.ok_or_else(|| TiffError::invalid_argument("tiff-rgba", msg))
}

#[inline]
pub(crate) fn check_buf_len(buf: &[u8], need: usize, msg: &'static str) -> TiffResult<()> {
    if buf.len() < need {
        return Err(TiffError::invalid_argument("tiff-rgba", msg));
    }
    Ok(())
}

#[inline]
pub(crate) fn read_u16_ne(bytes: &[u8]) -> u16 {
    u16::from_ne_bytes([bytes[0], bytes[1]])
}

#[inline]
pub(crate) fn sample32_to_u8(bytes: &[u8], sampleformat: u16) -> u8 {
    let raw = [bytes[0], bytes[1], bytes[2], bytes[3]];
    match sampleformat {
        tags::SAMPLEFORMAT_IEEEFP => {
            let v = f32::from_ne_bytes(raw);
            if v.is_nan() {
                0
            } else {
                (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
            }
        }
        tags::SAMPLEFORMAT_INT => {
            let v = i32::from_ne_bytes(raw);
            (((v as u32) ^ 0x8000_0000) >> 24) as u8
        }
        _ => (u32::from_ne_bytes(raw) >> 24) as u8,
    }
}

#[inline]
pub(crate) fn unpack_subbyte_sample(row: &[u8], sample_idx: usize, bps: usize) -> u8 {
    let samples_per_byte = 8 / bps;
    let byte = row[sample_idx / samples_per_byte];
    let shift = 8 - bps - (sample_idx % samples_per_byte) * bps;
    let mask = (1u8 << bps) - 1;
    (byte >> shift) & mask
}

#[inline]
pub(crate) fn scale_subbyte_to_u8(val: u8, bps: u16) -> u8 {
    let max = ((1u16 << bps) - 1) as u8;
    ((val as u16 * 255) / max as u16) as u8
}

#[inline]
pub(crate) fn premul_pixel(r: u8, g: u8, b: u8, a: u8, alpha: AlphaKind, ua: &[u8]) -> u32 {
    match alpha {
        AlphaKind::None => rgba_pack(r, g, b, 0xff),
        AlphaKind::Associated => rgba_pack(r, g, b, a),
        AlphaKind::Unassociated => {
            let base = (a as usize) * 256;
            rgba_pack(ua[base + r as usize], ua[base + g as usize], ua[base + b as usize], a)
        }
    }
}

#[inline]
pub(crate) fn scale_dot_range_u16(val: u16, dot_range: [u16; 2], b16: &[u8]) -> u8 {
    let [min_v, max_v] = dot_range;
    if (min_v == 0 && max_v == 65535) || max_v <= min_v {
        b16[val as usize]
    } else {
        let clamped = val.clamp(min_v, max_v) as u32;
        (((clamped - min_v as u32) * 255) / ((max_v - min_v) as u32)) as u8
    }
}

#[inline]
pub(crate) fn scale_dot_range_u8(val: u8, dot_range: [u16; 2], extended: bool) -> u8 {
    if !extended {
        return val;
    }
    let [min_v, max_v] = dot_range;
    if (min_v == 0 && max_v >= 255) || max_v <= min_v {
        val
    } else {
        let clamped = (val as u16).clamp(min_v, max_v) as u32;
        (((clamped - min_v as u32) * 255) / ((max_v - min_v) as u32)) as u8
    }
}

#[inline]
pub(crate) fn cmyk_to_abgr(c: u8, m: u8, y: u8, k: u8) -> u32 {
    let inv_k = 255u16 - k as u16;
    let r = ((inv_k * (255u16 - c as u16)) / 255) as u8;
    let g = ((inv_k * (255u16 - m as u16)) / 255) as u8;
    let b = ((inv_k * (255u16 - y as u16)) / 255) as u8;
    rgba_pack(r, g, b, 0xff)
}

pub(crate) fn put_packed_lut(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    cp: &[u8],
    table: &[u32],
) -> TiffResult<()> {
    let w = rect.w as usize;
    let h = rect.h as usize;
    let bps = ctx.effective_bps;
    let bps_usize = bps as usize;
    let src_stride_pixels = ctx.src_stride_pixels as usize;
    let src_x = ctx.src_x as usize;
    let src_y = ctx.src_y as usize;
    let pp_byte = 8 / bps_usize;
    let row_bytes = (src_stride_pixels * bps_usize).div_ceil(8);

    let need_bytes = (src_y + h - 1) * row_bytes + (src_x + w).div_ceil(pp_byte);
    if cp.len() < need_bytes {
        return Err(TiffError::invalid_argument(
            "tiff-rgba",
            "Truncated source buffer for packed LUT conversion",
        ));
    }

    for row_idx in 0..h {
        let src_row = &cp[(src_y + row_idx) * row_bytes..];
        let dst_row = rect.dst_row_mut(raster, row_idx);
        if bps == 8 {
            for (dst, &idx) in dst_row.iter_mut().zip(&src_row[src_x..src_x + w]) {
                *dst = table[idx as usize];
            }
        } else if src_x.is_multiple_of(pp_byte) {
            let start_byte = src_x / pp_byte;
            let mut written = 0usize;
            for &byte in &src_row[start_byte..] {
                let entry_base = (byte as usize) * pp_byte;
                let take = (w - written).min(pp_byte);
                dst_row[written..written + take]
                    .copy_from_slice(&table[entry_base..entry_base + take]);
                written += take;
                if written == w {
                    break;
                }
            }
        } else {
            for (px, dst) in dst_row.iter_mut().enumerate() {
                let sample_idx = src_x + px;
                let b = src_row[sample_idx / pp_byte] as usize;
                let k = sample_idx % pp_byte;
                *dst = table[b * pp_byte + k];
            }
        }
    }
    Ok(())
}

fn put_gray_contig(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    cp: &[u8],
) -> TiffResult<()> {
    let w = rect.w as usize;
    let h = rect.h as usize;
    let bps = ctx.effective_bps;
    let spp = ctx.effective_spp as usize;
    let src_stride = ctx.src_stride_pixels as usize;
    let src_x = ctx.src_x as usize;
    let src_y = ctx.src_y as usize;

    if bps <= 8 && spp == 1 {
        let table = require_ref(ctx.luts.bw_map.as_deref(), "Missing BWmap lookup table")?;
        return put_packed_lut(ctx, raster, rect, cp, table);
    }

    let is_white = ctx.effective_photometric == tags::PHOTOMETRIC_MINISWHITE;
    let bytes_per_sample = (bps as usize) / 8;
    let pixel_bytes = spp * bytes_per_sample;
    let row_bytes = src_stride * pixel_bytes;
    check_buf_len(
        cp,
        (src_y + h - 1) * row_bytes + (src_x + w) * pixel_bytes,
        "Truncated source buffer for contiguous grayscale",
    )?;

    for row_idx in 0..h {
        let src_row = &cp[(src_y + row_idx) * row_bytes + src_x * pixel_bytes..];
        let dst_row = rect.dst_row_mut(raster, row_idx);
        match bps {
            8 => {
                let map = ctx.luts.map.as_deref();
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let p = &src_row[px * pixel_bytes..];
                    let g = map.map_or(p[0], |m| m[p[0] as usize]);
                    // LibTIFF 4.7.2 copies alpha in 8-bit gray+alpha contig without premultiplying.
                    let a = if ctx.meta.alpha == AlphaKind::None {
                        0xff
                    } else {
                        p[1]
                    };
                    *dst = rgba_pack(g, g, g, a);
                }
            }
            16 => {
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let p = &src_row[px * pixel_bytes..];
                    let raw = read_u16_ne(p);
                    let mut g = (raw >> 8) as u8;
                    if is_white {
                        g = 255 - g;
                    }
                    *dst = rgba_pack(g, g, g, 0xff);
                }
            }
            32 => {
                let sf = ctx.meta.sampleformat;
                let ua = ctx.luts.ua_to_aa.as_deref().unwrap_or(&[]);
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let p = &src_row[px * pixel_bytes..];
                    let mut g = sample32_to_u8(p, sf);
                    if is_white {
                        g = 255 - g;
                    }
                    let a = if spp >= 2 { sample32_to_u8(&p[4..], sf) } else { 0xff };
                    *dst = premul_pixel(g, g, g, a, ctx.meta.alpha, ua);
                }
            }
            _ => {
                return Err(TiffError::Unsupported(format!(
                    "Unsupported grayscale BitsPerSample={bps}"
                )));
            }
        }
    }
    Ok(())
}

fn put_palette_contig(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    cp: &[u8],
) -> TiffResult<()> {
    let w = rect.w as usize;
    let h = rect.h as usize;
    let bps = ctx.effective_bps;
    let spp = ctx.effective_spp as usize;
    let src_stride = ctx.src_stride_pixels as usize;
    let src_x = ctx.src_x as usize;
    let src_y = ctx.src_y as usize;

    if bps <= 8 && spp == 1 {
        let table = require_ref(ctx.luts.pal_map.as_deref(), "Missing PALmap lookup table")?;
        return put_packed_lut(ctx, raster, rect, cp, table);
    }

    if bps == 8 {
        let row_bytes = src_stride * spp;
        check_buf_len(
            cp,
            (src_y + h - 1) * row_bytes + (src_x + w) * spp,
            "Truncated source buffer for contiguous palette",
        )?;
        let r8 = require_ref(ctx.luts.red_cmap.as_deref(), "Missing red colormap")?;
        let g8 = require_ref(ctx.luts.green_cmap.as_deref(), "Missing green colormap")?;
        let b8 = require_ref(ctx.luts.blue_cmap.as_deref(), "Missing blue colormap")?;
        for row_idx in 0..h {
            let src_row = &cp[(src_y + row_idx) * row_bytes + src_x * spp..];
            let dst_row = rect.dst_row_mut(raster, row_idx);
            for (px, dst) in dst_row.iter_mut().enumerate() {
                let idx = src_row[px * spp] as usize;
                *dst = rgba_pack(r8[idx], g8[idx], b8[idx], 0xff);
            }
        }
        return Ok(());
    }

    if bps == 16 {
        let cmap16 = require_ref(ctx.luts.cmap16.as_ref(), "Missing 16-bit colormap")?;
        let pixel_bytes = spp * 2;
        let row_bytes = src_stride * pixel_bytes;
        check_buf_len(
            cp,
            (src_y + h - 1) * row_bytes + (src_x + w) * pixel_bytes,
            "Truncated source buffer for 16-bit palette",
        )?;
        for row_idx in 0..h {
            let src_row = &cp[(src_y + row_idx) * row_bytes + src_x * pixel_bytes..];
            let dst_row = rect.dst_row_mut(raster, row_idx);
            for (px, dst) in dst_row.iter_mut().enumerate() {
                let idx = read_u16_ne(&src_row[px * pixel_bytes..]) as usize;
                *dst = rgba_pack(
                    (cmap16[0][idx] >> 8) as u8,
                    (cmap16[1][idx] >> 8) as u8,
                    (cmap16[2][idx] >> 8) as u8,
                    0xff,
                );
            }
        }
        return Ok(());
    }

    Err(TiffError::Unsupported(format!(
        "Unsupported palette BitsPerSample={bps}"
    )))
}

fn put_rgb_contig(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    cp: &[u8],
) -> TiffResult<()> {
    let w = rect.w as usize;
    let h = rect.h as usize;
    let bps = ctx.effective_bps;
    let spp = ctx.effective_spp as usize;
    let src_stride = ctx.src_stride_pixels as usize;
    let src_x = ctx.src_x as usize;
    let src_y = ctx.src_y as usize;
    let alpha = if ctx.effective_photometric == tags::PHOTOMETRIC_LOGLUV {
        AlphaKind::None
    } else {
        ctx.meta.alpha
    };
    let ua = ctx.luts.ua_to_aa.as_deref().unwrap_or(&[]);

    if bps < 8 {
        let row_bytes = (src_stride * (bps as usize) * spp).div_ceil(8);
        let need_bytes =
            (src_y + h - 1) * row_bytes + ((src_x + w) * (bps as usize) * spp).div_ceil(8);
        if cp.len() < need_bytes {
            return Err(TiffError::invalid_argument(
                "tiff-rgba",
                "Truncated source buffer for sub-byte RGB",
            ));
        }
        for row_idx in 0..h {
            let src_row = &cp[(src_y + row_idx) * row_bytes..];
            let dst_row = rect.dst_row_mut(raster, row_idx);
            for (px, dst) in dst_row.iter_mut().enumerate() {
                let base_sample = (src_x + px) * spp;
                let r = scale_subbyte_to_u8(
                    unpack_subbyte_sample(src_row, base_sample, bps as usize),
                    bps,
                );
                let g = scale_subbyte_to_u8(
                    unpack_subbyte_sample(src_row, base_sample + 1, bps as usize),
                    bps,
                );
                let b = scale_subbyte_to_u8(
                    unpack_subbyte_sample(src_row, base_sample + 2, bps as usize),
                    bps,
                );
                let a = if spp >= 4 && alpha != AlphaKind::None {
                    scale_subbyte_to_u8(
                        unpack_subbyte_sample(src_row, base_sample + 3, bps as usize),
                        bps,
                    )
                } else {
                    0xff
                };
                *dst = premul_pixel(r, g, b, a, alpha, ua);
            }
        }
        return Ok(());
    }

    let bytes_per_sample = (bps as usize) / 8;
    let pixel_bytes = spp * bytes_per_sample;
    let row_bytes = src_stride * pixel_bytes;
    let need_bytes = (src_y + h - 1) * row_bytes + (src_x + w) * pixel_bytes;
    if cp.len() < need_bytes {
        return Err(TiffError::invalid_argument(
            "tiff-rgba",
            "Truncated source buffer for contiguous RGB",
        ));
    }

    for row_idx in 0..h {
        let src_row = &cp[(src_y + row_idx) * row_bytes + src_x * pixel_bytes..];
        let dst_row = rect.dst_row_mut(raster, row_idx);
        match bps {
            8 => {
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let p = &src_row[px * pixel_bytes..];
                    let a = if spp >= 4 { p[3] } else { 0xff };
                    *dst = premul_pixel(p[0], p[1], p[2], a, alpha, ua);
                }
            }
            16 => {
                let b16 = require_ref(
                    ctx.luts.bitdepth_16_to_8.as_deref(),
                    "Missing Bitdepth16To8 LUT",
                )?;
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let p = &src_row[px * pixel_bytes..];
                    let r = b16[read_u16_ne(p) as usize];
                    let g = b16[read_u16_ne(&p[2..]) as usize];
                    let b = b16[read_u16_ne(&p[4..]) as usize];
                    let a = if spp >= 4 {
                        b16[read_u16_ne(&p[6..]) as usize]
                    } else {
                        0xff
                    };
                    *dst = premul_pixel(r, g, b, a, alpha, ua);
                }
            }
            32 => {
                let sf = ctx.meta.sampleformat;
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let p = &src_row[px * pixel_bytes..];
                    let r = sample32_to_u8(p, sf);
                    let g = sample32_to_u8(&p[4..], sf);
                    let b = sample32_to_u8(&p[8..], sf);
                    let a = if spp >= 4 {
                        sample32_to_u8(&p[12..], sf)
                    } else {
                        0xff
                    };
                    *dst = premul_pixel(r, g, b, a, alpha, ua);
                }
            }
            _ => {
                return Err(TiffError::Unsupported(format!(
                    "Unsupported RGB BitsPerSample={bps}"
                )));
            }
        }
    }
    Ok(())
}

fn put_cmyk_contig(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    cp: &[u8],
) -> TiffResult<()> {
    let w = rect.w as usize;
    let h = rect.h as usize;
    let bps = ctx.effective_bps;
    let spp = ctx.effective_spp as usize;
    let src_stride = ctx.src_stride_pixels as usize;
    let src_x = ctx.src_x as usize;
    let src_y = ctx.src_y as usize;
    let bytes_per_sample = (bps as usize) / 8;
    let pixel_bytes = spp * bytes_per_sample;
    let row_bytes = src_stride * pixel_bytes;
    let need_bytes = (src_y + h - 1) * row_bytes + (src_x + w) * pixel_bytes;
    if cp.len() < need_bytes {
        return Err(TiffError::invalid_argument(
            "tiff-rgba",
            "Truncated source buffer for contiguous CMYK",
        ));
    }

    let extended = ctx.meta.mode == RgbaDecodeMode::Extended;
    for row_idx in 0..h {
        let src_row = &cp[(src_y + row_idx) * row_bytes + src_x * pixel_bytes..];
        let dst_row = rect.dst_row_mut(raster, row_idx);
        match bps {
            8 => {
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let p = &src_row[px * pixel_bytes..];
                    let c = scale_dot_range_u8(p[0], ctx.meta.dot_range, extended);
                    let m = scale_dot_range_u8(p[1], ctx.meta.dot_range, extended);
                    let y = scale_dot_range_u8(p[2], ctx.meta.dot_range, extended);
                    let k = scale_dot_range_u8(p[3], ctx.meta.dot_range, extended);
                    *dst = cmyk_to_abgr(c, m, y, k);
                }
            }
            16 => {
                let b16 = require_ref(
                    ctx.luts.bitdepth_16_to_8.as_deref(),
                    "Missing Bitdepth16To8 LUT",
                )?;
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let p = &src_row[px * pixel_bytes..];
                    let c = scale_dot_range_u16(read_u16_ne(p), ctx.meta.dot_range, b16);
                    let m = scale_dot_range_u16(read_u16_ne(&p[2..]), ctx.meta.dot_range, b16);
                    let y = scale_dot_range_u16(read_u16_ne(&p[4..]), ctx.meta.dot_range, b16);
                    let k = scale_dot_range_u16(read_u16_ne(&p[6..]), ctx.meta.dot_range, b16);
                    *dst = cmyk_to_abgr(c, m, y, k);
                }
            }
            _ => {
                return Err(TiffError::Unsupported(format!(
                    "Unsupported CMYK BitsPerSample={bps}"
                )));
            }
        }
    }
    Ok(())
}

fn put_ycbcr_contig(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    cp: &[u8],
) -> TiffResult<()> {
    let w = rect.w as usize;
    let h = rect.h as usize;
    let src_stride = ctx.src_stride_pixels as usize;
    let [hs, vs] = ctx.meta.ycbcr_subsampling;
    let h_sub = hs as usize;
    let v_sub = vs as usize;
    let y_count = h_sub * v_sub;
    let mcu_bytes = y_count + 2;
    let band_bytes = src_stride.div_ceil(h_sub) * mcu_bytes;
    let y_start = ctx.src_y as usize;
    let x_start = ctx.src_x as usize;

    let max_band = (y_start + h - 1) / v_sub;
    let max_mcu = (x_start + w - 1) / h_sub;
    let need_bytes = max_band * band_bytes + (max_mcu + 1) * mcu_bytes;
    if cp.len() < need_bytes {
        return Err(TiffError::invalid_argument(
            "tiff-rgba",
            "Truncated source buffer for contiguous YCbCr",
        ));
    }

    let conv = require_ref(ctx.luts.ycbcr_to_rgb.as_deref(), "Missing YCbCrToRgb converter")?;

    for row_idx in 0..h {
        let src_y = y_start + row_idx;
        let band = &cp[(src_y / v_sub) * band_bytes..];
        let y_row_off = (src_y % v_sub) * h_sub;
        let dst_row = rect.dst_row_mut(raster, row_idx);
        for (px, dst) in dst_row.iter_mut().enumerate() {
            let src_x = x_start + px;
            let mcu = &band[(src_x / h_sub) * mcu_bytes..];
            let luma = mcu[y_row_off + (src_x % h_sub)];
            let cb = mcu[y_count];
            let cr = mcu[y_count + 1];
            let [r, g, b] = conv.ycbcr8_to_rgb8(luma, cb, cr);
            *dst = rgba_pack(r, g, b, 0xff);
        }
    }
    Ok(())
}

pub(crate) fn lab8_sample_to_signed(sample: u8, photometric: u16) -> i32 {
    if photometric == tags::PHOTOMETRIC_CIELAB {
        (sample as i8) as i32
    } else {
        (sample as i32) - 128
    }
}

pub(crate) fn lab16_sample_to_signed(sample: u16, photometric: u16) -> i32 {
    if photometric == tags::PHOTOMETRIC_CIELAB {
        (sample as i16) as i32
    } else {
        (sample as i32) - 32768
    }
}

fn put_cielab_contig(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    cp: &[u8],
) -> TiffResult<()> {
    let w = rect.w as usize;
    let h = rect.h as usize;
    let bps = ctx.effective_bps;
    let spp = ctx.effective_spp as usize;
    let src_stride = ctx.src_stride_pixels as usize;
    let src_x = ctx.src_x as usize;
    let src_y = ctx.src_y as usize;
    let pixel_bytes = spp * ((bps as usize) / 8);
    let row_bytes = src_stride * pixel_bytes;
    let need_bytes = (src_y + h - 1) * row_bytes + (src_x + w) * pixel_bytes;
    if cp.len() < need_bytes {
        return Err(TiffError::invalid_argument(
            "tiff-rgba",
            "Truncated source buffer for contiguous CIE L*a*b*",
        ));
    }

    let conv = require_ref(
        ctx.luts.cielab_to_rgb.as_deref(),
        "Missing CieLabToRgb converter",
    )?;

    for row_idx in 0..h {
        let src_row = &cp[(src_y + row_idx) * row_bytes + src_x * pixel_bytes..];
        let dst_row = rect.dst_row_mut(raster, row_idx);
        for (px, dst) in dst_row.iter_mut().enumerate() {
            let p = &src_row[px * pixel_bytes..];
            let (x, y, z) = if bps == 8 {
                let l = p[0] as u32;
                let a = lab8_sample_to_signed(p[1], ctx.effective_photometric);
                let b = lab8_sample_to_signed(p[2], ctx.effective_photometric);
                conv.cielab_to_xyz(l, a, b)
            } else {
                let l = read_u16_ne(p) as u32;
                let a = lab16_sample_to_signed(read_u16_ne(&p[2..]), ctx.effective_photometric);
                let b = lab16_sample_to_signed(read_u16_ne(&p[4..]), ctx.effective_photometric);
                conv.cielab16_to_xyz(l, a, b)
            };
            let (r, g, b) = conv.xyz_to_rgb(x, y, z);
            *dst = rgba_pack(r as u8, g as u8, b as u8, 0xff);
        }
    }
    Ok(())
}

/// Default [`crate::RgbaPutSink::put_contig`] implementation.
pub fn put_contig_default(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    cp: &[u8],
) -> TiffResult<()> {
    if rect.w == 0 || rect.h == 0 {
        return Ok(());
    }
    match ctx.effective_photometric {
        tags::PHOTOMETRIC_MINISWHITE | tags::PHOTOMETRIC_MINISBLACK | tags::PHOTOMETRIC_LOGL => {
            put_gray_contig(ctx, raster, rect, cp)
        }
        tags::PHOTOMETRIC_PALETTE => put_palette_contig(ctx, raster, rect, cp),
        tags::PHOTOMETRIC_RGB | tags::PHOTOMETRIC_LOGLUV => put_rgb_contig(ctx, raster, rect, cp),
        tags::PHOTOMETRIC_SEPARATED => put_cmyk_contig(ctx, raster, rect, cp),
        tags::PHOTOMETRIC_YCBCR => put_ycbcr_contig(ctx, raster, rect, cp),
        tags::PHOTOMETRIC_CIELAB | tags::PHOTOMETRIC_ICCLAB | tags::PHOTOMETRIC_ITULAB => {
            put_cielab_contig(ctx, raster, rect, cp)
        }
        other => Err(TiffError::Unsupported(format!(
            "Unsupported contiguous photometric {other}"
        ))),
    }
}
