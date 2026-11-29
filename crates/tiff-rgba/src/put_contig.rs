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

//! Contiguous (`PLANARCONFIG_CONTIG`) RGBA pixel conversion kernels and shared
//! channel-slice helpers reused by `PLANARCONFIG_SEPARATE`.

use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags;

use crate::types::{rgba_pack, AlphaKind, PutContext, PutRect, RgbaDecodeMode};

#[inline]
pub(crate) fn require_ref<'a, T: ?Sized>(opt: Option<&'a T>, msg: &'static str) -> TiffResult<&'a T> {
    match opt {
        Some(v) => Ok(v),
        None => Err(TiffError::invalid_argument("tiff-rgba", msg)),
    }
}

#[inline]
pub(crate) fn check_buf_len(buf: &[u8], need: usize, msg: &'static str) -> TiffResult<()> {
    if buf.len() < need {
        return Err(TiffError::invalid_argument("tiff-rgba", msg));
    }
    Ok(())
}

#[inline]
pub(crate) fn check_lut_len<T>(lut: &[T], min_len: usize, msg: &'static str) -> TiffResult<()> {
    if lut.len() < min_len {
        return Err(TiffError::invalid_argument("tiff-rgba", msg));
    }
    Ok(())
}

#[inline]
pub(crate) fn checked_mul(a: usize, b: usize) -> TiffResult<usize> {
    match a.checked_mul(b) {
        Some(v) => Ok(v),
        None => Err(TiffError::integer_overflow("tiff-rgba")),
    }
}

#[inline]
pub(crate) fn checked_add(a: usize, b: usize) -> TiffResult<usize> {
    match a.checked_add(b) {
        Some(v) => Ok(v),
        None => Err(TiffError::integer_overflow("tiff-rgba")),
    }
}

#[inline]
pub(crate) fn checked_div_ceil_8(bits: usize) -> TiffResult<usize> {
    Ok(checked_add(bits, 7)? / 8)
}

#[inline]
pub(crate) fn checked_src_stride(rect: &PutRect) -> TiffResult<usize> {
    let Some(sum) = i64::from(rect.w).checked_add(rect.fromskew) else {
        return Err(TiffError::integer_overflow("tiff-rgba"));
    };
    match usize::try_from(sum) {
        Ok(v) => Ok(v),
        Err(_) => Err(TiffError::invalid_argument(
            "tiff-rgba",
            "Negative source row stride",
        )),
    }
}

#[inline]
pub(crate) fn check_min_spp(spp: u16, min: u16) -> TiffResult<usize> {
    if spp < min {
        return Err(TiffError::invalid_argument(
            "tiff-rgba",
            "SamplesPerPixel below photometric requirement",
        ));
    }
    Ok(spp as usize)
}

#[inline]
pub(crate) fn check_ycbcr_params(ctx: &PutContext<'_>) -> TiffResult<(usize, usize, usize, usize)> {
    if ctx.effective_bps != 8 || ctx.effective_spp != 3 {
        return Err(TiffError::Unsupported(format!(
            "Unsupported YCbCr BitsPerSample={} SamplesPerPixel={}",
            ctx.effective_bps, ctx.effective_spp
        )));
    }
    let [hs, vs] = ctx.meta.ycbcr_subsampling;
    if hs == 0 || vs == 0 {
        return Err(TiffError::invalid_argument(
            "tiff-rgba",
            "YCbCr subsampling factors must be non-zero",
        ));
    }
    let h_sub = hs as usize;
    let v_sub = vs as usize;
    let x_off = ctx.src_mcu_offset[0] as usize;
    let y_off = ctx.src_mcu_offset[1] as usize;
    if x_off >= h_sub || y_off >= v_sub {
        return Err(TiffError::invalid_argument(
            "tiff-rgba",
            "YCbCr src_mcu_offset exceeds subsampling factor",
        ));
    }
    Ok((h_sub, v_sub, x_off, y_off))
}

#[inline]
pub(crate) fn checked_subbyte_offset(bit_off: u8, bps: u16) -> TiffResult<usize> {
    debug_assert!(matches!(bps, 1 | 2 | 4));
    let bo = usize::from(bit_off);
    let b = usize::from(bps);
    if bo >= 8 || !bo.is_multiple_of(b) {
        return Err(TiffError::invalid_argument(
            "tiff-rgba",
            "Invalid sub-byte src_bit_offset alignment",
        ));
    }
    Ok(bo)
}

#[inline]
pub(crate) fn checked_byte_row_layout(
    src_stride: usize,
    w: usize,
    h: usize,
    row_pixel_bytes: usize,
    active_pixel_bytes: usize,
) -> TiffResult<(usize, usize)> {
    let row_bytes = checked_mul(src_stride, row_pixel_bytes)?;
    let active_bytes = checked_mul(w, active_pixel_bytes)?;
    let prev_rows = checked_mul(h - 1, row_bytes)?;
    let need_bytes = checked_add(prev_rows, active_bytes)?;
    Ok((row_bytes, need_bytes))
}

#[inline]
pub(crate) fn checked_subbyte_row_layout(
    src_stride: usize,
    w: usize,
    h: usize,
    bps: usize,
    spp: usize,
    bit_off: usize,
) -> TiffResult<(usize, usize)> {
    let px_bits = checked_mul(bps, spp)?;
    let row_bits = checked_mul(src_stride, px_bits)?;
    let row_bytes = checked_div_ceil_8(row_bits)?;
    let active_bits = checked_add(bit_off, checked_mul(w, px_bits)?)?;
    let active_bytes = checked_div_ceil_8(active_bits)?;
    let prev_rows = checked_mul(h - 1, row_bytes)?;
    let need_bytes = checked_add(prev_rows, active_bytes)?;
    Ok((row_bytes, need_bytes))
}

#[inline]
pub(crate) fn require_ua_lut<'a>(ctx: &'a PutContext<'_>, alpha: AlphaKind) -> TiffResult<&'a [u8]> {
    if alpha == AlphaKind::Unassociated {
        let ua = require_ref(ctx.luts.ua_to_aa.as_deref(), "Missing UaToAa LUT")?;
        check_lut_len(ua, 65536, "UaToAa LUT shorter than 65536 bytes")?;
        Ok(ua)
    } else {
        Ok(&[])
    }
}

#[inline]
pub(crate) fn require_b16_lut<'a>(ctx: &'a PutContext<'_>) -> TiffResult<&'a [u8]> {
    let b16 = require_ref(
        ctx.luts.bitdepth_16_to_8.as_deref(),
        "Missing Bitdepth16To8 LUT",
    )?;
    check_lut_len(b16, 65536, "Bitdepth16To8 LUT shorter than 65536 bytes")?;
    Ok(b16)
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
pub(crate) fn unpack_subbyte_bit(row: &[u8], bit_idx: usize, bps: usize) -> u8 {
    let byte = row[bit_idx / 8];
    let shift = 8 - bps - (bit_idx % 8);
    let mask = (1u8 << bps) - 1;
    (byte >> shift) & mask
}

#[inline]
pub(crate) fn scale_subbyte_to_u8(val: u8, bps: u16) -> u8 {
    let max = ((1u16 << bps) - 1) as u8;
    ((val as u16 * 255) / max as u16) as u8
}

#[inline]
pub(crate) fn pack_rgba_sample([r, g, b, a]: [u8; 4], alpha: AlphaKind, ua: &[u8]) -> u32 {
    match alpha {
        AlphaKind::None => rgba_pack(r, g, b, 0xff),
        AlphaKind::Associated => rgba_pack(r, g, b, a),
        AlphaKind::Unassociated => {
            let base = (a as usize) * 256;
            rgba_pack(
                ua[base + r as usize],
                ua[base + g as usize],
                ua[base + b as usize],
                a,
            )
        }
    }
}

#[inline]
pub(crate) fn write_rgba_row_with<F>(
    dst_row: &mut [u32],
    alpha: AlphaKind,
    ua: &[u8],
    mut read_rgba: F,
) where
    F: FnMut(usize) -> [u8; 4],
{
    for (px, dst) in dst_row.iter_mut().enumerate() {
        *dst = pack_rgba_sample(read_rgba(px), alpha, ua);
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

#[inline]
pub(crate) fn lab8_sample_to_signed(sample: u8, photometric: u16) -> i32 {
    if photometric == tags::PHOTOMETRIC_CIELAB {
        (sample as i8) as i32
    } else {
        (sample as i32) - 128
    }
}

#[inline]
pub(crate) fn lab16_sample_to_signed(sample: u16, photometric: u16) -> i32 {
    if photometric == tags::PHOTOMETRIC_CIELAB {
        (sample as i16) as i32
    } else {
        (sample as i32) - 32768
    }
}

/// Converts packed 1/2/4/8-bit single-channel LUT samples starting at `(0, 0)` with
/// sub-byte phase `ctx.src_bit_offset`.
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
    if !matches!(bps, 1 | 2 | 4 | 8) {
        return Err(TiffError::Unsupported(format!(
            "Unsupported packed LUT BitsPerSample={bps}"
        )));
    }
    let bps_usize = bps as usize;
    let pp_byte = 8 / bps_usize;
    check_lut_len(
        table,
        256 * pp_byte,
        "Packed LUT shorter than expected entries",
    )?;
    let src_stride = checked_src_stride(&rect)?;

    if bps == 8 {
        let (row_bytes, need_bytes) = checked_byte_row_layout(src_stride, w, h, 1, 1)?;
        check_buf_len(cp, need_bytes, "Truncated source buffer for packed LUT")?;
        let mut dst = rect.prepare_dst(raster)?;
        for row_idx in 0..h {
            let src_row = &cp[row_idx * row_bytes..];
            let dst_row = dst.row_mut(row_idx);
            for (d, &idx) in dst_row.iter_mut().zip(&src_row[..w]) {
                *d = table[idx as usize];
            }
        }
        return Ok(());
    }

    let bit_off = checked_subbyte_offset(ctx.src_bit_offset, bps)?;
    let (row_bytes, need_bytes) = checked_subbyte_row_layout(src_stride, w, h, bps_usize, 1, bit_off)?;
    check_buf_len(cp, need_bytes, "Truncated source buffer for packed LUT")?;
    let mut dst = rect.prepare_dst(raster)?;

    for row_idx in 0..h {
        let src_row = &cp[row_idx * row_bytes..];
        let dst_row = dst.row_mut(row_idx);
        if bit_off == 0 {
            let mut written = 0usize;
            for &byte in src_row {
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
                let bit = bit_off + px * bps_usize;
                let byte = src_row[bit / 8] as usize;
                let k = (bit % 8) / bps_usize;
                *dst = table[byte * pp_byte + k];
            }
        }
    }
    Ok(())
}

/// Shared sub-byte (`1/2/4`-bit) grayscale + optional alpha row converter starting at `(0, 0)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn put_gray_subbyte(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    g_plane: &[u8],
    a_plane: Option<&[u8]>,
    row_bytes: usize,
    bit_off: usize,
    is_white: bool,
    alpha: AlphaKind,
) -> TiffResult<()> {
    let h = rect.h as usize;
    let bps = ctx.effective_bps;
    let bps_usize = bps as usize;
    let effective_alpha = if a_plane.is_some() { alpha } else { AlphaKind::None };
    let ua = require_ua_lut(ctx, effective_alpha)?;

    for row_idx in 0..h {
        let off = row_idx * row_bytes;
        let g_row = &g_plane[off..];
        let a_row = a_plane.map_or(&[][..], |p| &p[off..]);
        let dst_row = rect.try_dst_row_mut(raster, row_idx)?;
        write_rgba_row_with(dst_row, effective_alpha, ua, |px| {
            let bit = bit_off + px * bps_usize;
            let mut g = scale_subbyte_to_u8(unpack_subbyte_bit(g_row, bit, bps_usize), bps);
            if is_white {
                g = 255 - g;
            }
            let a = if a_plane.is_some() {
                scale_subbyte_to_u8(unpack_subbyte_bit(a_row, bit, bps_usize), bps)
            } else {
                0xff
            };
            [g, g, g, a]
        });
    }
    Ok(())
}

/// Shared 32-bit grayscale + optional alpha row converter starting at `(0, 0)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn put_gray_32(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    g_plane: &[u8],
    a_plane: Option<&[u8]>,
    row_bytes: usize,
    step: usize,
    is_white: bool,
    alpha: AlphaKind,
) -> TiffResult<()> {
    let h = rect.h as usize;
    let sf = ctx.meta.sampleformat;
    let effective_alpha = if a_plane.is_some() { alpha } else { AlphaKind::None };
    let ua = require_ua_lut(ctx, effective_alpha)?;

    for row_idx in 0..h {
        let off = row_idx * row_bytes;
        let g_row = &g_plane[off..];
        let a_row = a_plane.map_or(&[][..], |p| &p[off..]);
        let dst_row = rect.try_dst_row_mut(raster, row_idx)?;
        write_rgba_row_with(dst_row, effective_alpha, ua, |px| {
            let off_px = px * step;
            let mut g = sample32_to_u8(&g_row[off_px..], sf);
            if is_white {
                g = 255 - g;
            }
            let a = if a_plane.is_some() {
                sample32_to_u8(&a_row[off_px..], sf)
            } else {
                0xff
            };
            [g, g, g, a]
        });
    }
    Ok(())
}

/// Shared sub-byte (`1/2/4`-bit) RGB(A) row converter for both contig and separate slices.
#[allow(clippy::too_many_arguments)]
pub(crate) fn put_rgb_subbyte(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    planes: [&[u8]; 4],
    bit_offs: [usize; 4],
    px_bit_stride: usize,
    row_bytes: usize,
    has_alpha: bool,
    alpha: AlphaKind,
) -> TiffResult<()> {
    let h = rect.h as usize;
    let bps = ctx.effective_bps;
    let bps_usize = bps as usize;
    let effective_alpha = if has_alpha { alpha } else { AlphaKind::None };
    let ua = require_ua_lut(ctx, effective_alpha)?;
    let mut dst = rect.prepare_dst(raster)?;

    for row_idx in 0..h {
        let off = row_idx * row_bytes;
        let r_row = &planes[0][off..];
        let g_row = &planes[1][off..];
        let b_row = &planes[2][off..];
        let a_row = if has_alpha { &planes[3][off..] } else { &[] };
        let dst_row = dst.row_mut(row_idx);
        write_rgba_row_with(dst_row, effective_alpha, ua, |px| {
            let base = px * px_bit_stride;
            let r = scale_subbyte_to_u8(unpack_subbyte_bit(r_row, bit_offs[0] + base, bps_usize), bps);
            let g = scale_subbyte_to_u8(unpack_subbyte_bit(g_row, bit_offs[1] + base, bps_usize), bps);
            let b = scale_subbyte_to_u8(unpack_subbyte_bit(b_row, bit_offs[2] + base, bps_usize), bps);
            let a = if has_alpha {
                scale_subbyte_to_u8(unpack_subbyte_bit(a_row, bit_offs[3] + base, bps_usize), bps)
            } else {
                0xff
            };
            [r, g, b, a]
        });
    }
    Ok(())
}

/// Shared `8/16/32`-bit RGB(A) channel-slice kernel used by contig RGB, separate RGB,
/// and LibTIFF separate gray+alpha (`(p0, p0, p0, pa)`).
pub(crate) fn put_rgb_rows(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    planes: [&[u8]; 4],
    row_bytes: usize,
    step: usize,
    alpha: AlphaKind,
) -> TiffResult<()> {
    let h = rect.h as usize;
    let bps = ctx.effective_bps;
    let has_alpha = alpha != AlphaKind::None;
    let effective_alpha = alpha;
    let ua = require_ua_lut(ctx, effective_alpha)?;
    let mut dst = rect.prepare_dst(raster)?;

    match bps {
        8 => {
            for row_idx in 0..h {
                let off = row_idx * row_bytes;
                let r_row = &planes[0][off..];
                let g_row = &planes[1][off..];
                let b_row = &planes[2][off..];
                let a_row = if has_alpha { &planes[3][off..] } else { &[] };
                let dst_row = dst.row_mut(row_idx);
                write_rgba_row_with(dst_row, effective_alpha, ua, |px| {
                    let si = px * step;
                    let a = if has_alpha { a_row[si] } else { 0xff };
                    [r_row[si], g_row[si], b_row[si], a]
                });
            }
            Ok(())
        }
        16 => {
            let b16 = require_b16_lut(ctx)?;
            for row_idx in 0..h {
                let off = row_idx * row_bytes;
                let r_row = &planes[0][off..];
                let g_row = &planes[1][off..];
                let b_row = &planes[2][off..];
                let a_row = if has_alpha { &planes[3][off..] } else { &[] };
                let dst_row = dst.row_mut(row_idx);
                write_rgba_row_with(dst_row, effective_alpha, ua, |px| {
                    let si = px * step;
                    let r = b16[read_u16_ne(&r_row[si..]) as usize];
                    let g = b16[read_u16_ne(&g_row[si..]) as usize];
                    let b = b16[read_u16_ne(&b_row[si..]) as usize];
                    let a = if has_alpha {
                        b16[read_u16_ne(&a_row[si..]) as usize]
                    } else {
                        0xff
                    };
                    [r, g, b, a]
                });
            }
            Ok(())
        }
        32 => {
            let sf = ctx.meta.sampleformat;
            for row_idx in 0..h {
                let off = row_idx * row_bytes;
                let r_row = &planes[0][off..];
                let g_row = &planes[1][off..];
                let b_row = &planes[2][off..];
                let a_row = if has_alpha { &planes[3][off..] } else { &[] };
                let dst_row = dst.row_mut(row_idx);
                write_rgba_row_with(dst_row, effective_alpha, ua, |px| {
                    let si = px * step;
                    let r = sample32_to_u8(&r_row[si..], sf);
                    let g = sample32_to_u8(&g_row[si..], sf);
                    let b = sample32_to_u8(&b_row[si..], sf);
                    let a = if has_alpha {
                        sample32_to_u8(&a_row[si..], sf)
                    } else {
                        0xff
                    };
                    [r, g, b, a]
                });
            }
            Ok(())
        }
        _ => Err(TiffError::Unsupported(format!(
            "Unsupported RGB BitsPerSample={bps}"
        ))),
    }
}

/// Shared `8/16`-bit CMYK channel-slice kernel for contig and separate planes.
pub(crate) fn put_cmyk_rows(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    planes: [&[u8]; 4],
    row_bytes: usize,
    step: usize,
) -> TiffResult<()> {
    let h = rect.h as usize;
    let bps = ctx.effective_bps;
    let extended = ctx.meta.mode == RgbaDecodeMode::Extended;
    let mut dst = rect.prepare_dst(raster)?;
    match bps {
        8 => {
            for row_idx in 0..h {
                let off = row_idx * row_bytes;
                let c_row = &planes[0][off..];
                let m_row = &planes[1][off..];
                let y_row = &planes[2][off..];
                let k_row = &planes[3][off..];
                let dst_row = dst.row_mut(row_idx);
                for (px, d) in dst_row.iter_mut().enumerate() {
                    let si = px * step;
                    let c = scale_dot_range_u8(c_row[si], ctx.meta.dot_range, extended);
                    let m = scale_dot_range_u8(m_row[si], ctx.meta.dot_range, extended);
                    let y = scale_dot_range_u8(y_row[si], ctx.meta.dot_range, extended);
                    let k = scale_dot_range_u8(k_row[si], ctx.meta.dot_range, extended);
                    *d = cmyk_to_abgr(c, m, y, k);
                }
            }
            Ok(())
        }
        16 => {
            let b16 = require_b16_lut(ctx)?;
            for row_idx in 0..h {
                let off = row_idx * row_bytes;
                let c_row = &planes[0][off..];
                let m_row = &planes[1][off..];
                let y_row = &planes[2][off..];
                let k_row = &planes[3][off..];
                let dst_row = dst.row_mut(row_idx);
                for (px, d) in dst_row.iter_mut().enumerate() {
                    let si = px * step;
                    let c = scale_dot_range_u16(read_u16_ne(&c_row[si..]), ctx.meta.dot_range, b16);
                    let m = scale_dot_range_u16(read_u16_ne(&m_row[si..]), ctx.meta.dot_range, b16);
                    let y = scale_dot_range_u16(read_u16_ne(&y_row[si..]), ctx.meta.dot_range, b16);
                    let k = scale_dot_range_u16(read_u16_ne(&k_row[si..]), ctx.meta.dot_range, b16);
                    *d = cmyk_to_abgr(c, m, y, k);
                }
            }
            Ok(())
        }
        _ => Err(TiffError::Unsupported(format!(
            "Unsupported CMYK BitsPerSample={bps}"
        ))),
    }
}

/// Shared `8/16`-bit CIE/ICC/ITU L*a*b* channel-slice kernel for contig and separate planes.
pub(crate) fn put_cielab_rows(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    planes: [&[u8]; 3],
    row_bytes: usize,
    step: usize,
) -> TiffResult<()> {
    let h = rect.h as usize;
    let bps = ctx.effective_bps;
    let conv = require_ref(
        ctx.luts.cielab_to_rgb.as_deref(),
        "Missing CieLabToRgb converter",
    )?;
    let phot = ctx.effective_photometric;
    match bps {
        8 => {
            for row_idx in 0..h {
                let off = row_idx * row_bytes;
                let l_row = &planes[0][off..];
                let a_row = &planes[1][off..];
                let b_row = &planes[2][off..];
                let dst_row = rect.try_dst_row_mut(raster, row_idx)?;
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let si = px * step;
                    let l = l_row[si] as u32;
                    let a = lab8_sample_to_signed(a_row[si], phot);
                    let b = lab8_sample_to_signed(b_row[si], phot);
                    let (x, y, z) = conv.cielab_to_xyz(l, a, b);
                    let (r, g, b_out) = conv.xyz_to_rgb(x, y, z);
                    *dst = rgba_pack(r as u8, g as u8, b_out as u8, 0xff);
                }
            }
            Ok(())
        }
        16 => {
            for row_idx in 0..h {
                let off = row_idx * row_bytes;
                let l_row = &planes[0][off..];
                let a_row = &planes[1][off..];
                let b_row = &planes[2][off..];
                let dst_row = rect.try_dst_row_mut(raster, row_idx)?;
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let si = px * step;
                    let l = read_u16_ne(&l_row[si..]) as u32;
                    let a = lab16_sample_to_signed(read_u16_ne(&a_row[si..]), phot);
                    let b = lab16_sample_to_signed(read_u16_ne(&b_row[si..]), phot);
                    let (x, y, z) = conv.cielab16_to_xyz(l, a, b);
                    let (r, g, b_out) = conv.xyz_to_rgb(x, y, z);
                    *dst = rgba_pack(r as u8, g as u8, b_out as u8, 0xff);
                }
            }
            Ok(())
        }
        _ => Err(TiffError::Unsupported(format!(
            "Unsupported CIE L*a*b* BitsPerSample={bps}"
        ))),
    }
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
    let spp = check_min_spp(ctx.effective_spp, 1)?;

    if bps <= 8 && spp == 1 {
        let table = require_ref(ctx.luts.bw_map.as_deref(), "Missing BWmap lookup table")?;
        return put_packed_lut(ctx, raster, rect, cp, table);
    }

    let is_white = ctx.effective_photometric == tags::PHOTOMETRIC_MINISWHITE;
    let src_stride = checked_src_stride(&rect)?;

    match bps {
        8 => {
            if let Some(m) = ctx.luts.map.as_deref() {
                check_lut_len(m, 256, "Grayscale Map LUT shorter than 256 entries")?;
            }
            let (row_bytes, need_bytes) = checked_byte_row_layout(src_stride, w, h, spp, spp)?;
            check_buf_len(
                cp,
                need_bytes,
                "Truncated source buffer for contiguous grayscale",
            )?;
            let map = ctx.luts.map.as_deref();
            // Upstream PickContigCase uses putagreytile only when alpha != 0 && spp == 2
            // (copying raw p[1] without premultiplication); spp >= 3 uses putgreytile (0xff).
            let copy_alpha = ctx.meta.alpha != AlphaKind::None && spp == 2;
            for row_idx in 0..h {
                let src_row = &cp[row_idx * row_bytes..];
                let dst_row = rect.try_dst_row_mut(raster, row_idx)?;
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let p = &src_row[px * spp..];
                    let g = map.map_or(p[0], |m| m[p[0] as usize]);
                    let a = if copy_alpha { p[1] } else { 0xff };
                    *dst = rgba_pack(g, g, g, a);
                }
            }
            Ok(())
        }
        16 => {
            if let Some(bw) = ctx.luts.bw_map.as_deref() {
                check_lut_len(bw, 256, "16-bit BWmap shorter than 256 entries")?;
            }
            let pixel_bytes = checked_mul(spp, 2)?;
            let (row_bytes, need_bytes) =
                checked_byte_row_layout(src_stride, w, h, pixel_bytes, pixel_bytes)?;
            check_buf_len(
                cp,
                need_bytes,
                "Truncated source buffer for contiguous 16-bit grayscale",
            )?;
            let bw_map = ctx.luts.bw_map.as_deref();
            for row_idx in 0..h {
                let src_row = &cp[row_idx * row_bytes..];
                let dst_row = rect.try_dst_row_mut(raster, row_idx)?;
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let raw = read_u16_ne(&src_row[px * pixel_bytes..]);
                    let idx = (raw >> 8) as usize;
                    *dst = match bw_map {
                        Some(bw) => bw[idx],
                        None => {
                            let mut g = idx as u8;
                            if is_white {
                                g = 255 - g;
                            }
                            rgba_pack(g, g, g, 0xff)
                        }
                    };
                }
            }
            Ok(())
        }
        32 => {
            let pixel_bytes = checked_mul(spp, 4)?;
            let (row_bytes, need_bytes) =
                checked_byte_row_layout(src_stride, w, h, pixel_bytes, pixel_bytes)?;
            check_buf_len(
                cp,
                need_bytes,
                "Truncated source buffer for contiguous 32-bit grayscale",
            )?;
            let a_plane = (spp >= 2).then(|| &cp[4..]);
            put_gray_32(
                ctx,
                raster,
                rect,
                cp,
                a_plane,
                row_bytes,
                pixel_bytes,
                is_white,
                ctx.meta.alpha,
            )
        }
        _ => Err(TiffError::Unsupported(format!(
            "Unsupported grayscale BitsPerSample={bps}"
        ))),
    }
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
    let spp = check_min_spp(ctx.effective_spp, 1)?;

    if bps <= 8 && spp == 1 {
        let table = require_ref(ctx.luts.pal_map.as_deref(), "Missing PALmap lookup table")?;
        return put_packed_lut(ctx, raster, rect, cp, table);
    }

    let src_stride = checked_src_stride(&rect)?;

    match bps {
        8 => {
            let r8 = require_ref(ctx.luts.red_cmap.as_deref(), "Missing red colormap")?;
            let g8 = require_ref(ctx.luts.green_cmap.as_deref(), "Missing green colormap")?;
            let b8 = require_ref(ctx.luts.blue_cmap.as_deref(), "Missing blue colormap")?;
            check_lut_len(r8, 256, "Red colormap shorter than 256 entries")?;
            check_lut_len(g8, 256, "Green colormap shorter than 256 entries")?;
            check_lut_len(b8, 256, "Blue colormap shorter than 256 entries")?;
            let (row_bytes, need_bytes) = checked_byte_row_layout(src_stride, w, h, spp, spp)?;
            check_buf_len(cp, need_bytes, "Truncated source buffer for contiguous palette")?;
            for row_idx in 0..h {
                let src_row = &cp[row_idx * row_bytes..];
                let dst_row = rect.try_dst_row_mut(raster, row_idx)?;
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let idx = src_row[px * spp] as usize;
                    *dst = rgba_pack(r8[idx], g8[idx], b8[idx], 0xff);
                }
            }
            Ok(())
        }
        16 => {
            let cmap16 = require_ref(ctx.luts.cmap16.as_ref(), "Missing 16-bit colormap")?;
            check_lut_len(&cmap16[0], 65536, "16-bit red colormap shorter than 65536")?;
            check_lut_len(&cmap16[1], 65536, "16-bit green colormap shorter than 65536")?;
            check_lut_len(&cmap16[2], 65536, "16-bit blue colormap shorter than 65536")?;
            let pixel_bytes = checked_mul(spp, 2)?;
            let (row_bytes, need_bytes) =
                checked_byte_row_layout(src_stride, w, h, pixel_bytes, pixel_bytes)?;
            check_buf_len(cp, need_bytes, "Truncated source buffer for 16-bit palette")?;
            for row_idx in 0..h {
                let src_row = &cp[row_idx * row_bytes..];
                let dst_row = rect.try_dst_row_mut(raster, row_idx)?;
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
            Ok(())
        }
        _ => Err(TiffError::Unsupported(format!(
            "Unsupported palette BitsPerSample={bps}"
        ))),
    }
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
    let spp = check_min_spp(ctx.effective_spp, 3)?;
    let alpha = if ctx.effective_photometric == tags::PHOTOMETRIC_LOGLUV {
        AlphaKind::None
    } else {
        ctx.meta.alpha
    };
    let has_alpha = spp >= 4 && alpha != AlphaKind::None;
    let src_stride = checked_src_stride(&rect)?;

    if matches!(bps, 1 | 2 | 4) {
        let bit_off = checked_subbyte_offset(ctx.src_bit_offset, bps)?;
        let bps_usize = bps as usize;
        let (row_bytes, need_bytes) =
            checked_subbyte_row_layout(src_stride, w, h, bps_usize, spp, bit_off)?;
        check_buf_len(cp, need_bytes, "Truncated source buffer for sub-byte RGB")?;
        let px_bit_stride = checked_mul(spp, bps_usize)?;
        let bit_offs = [
            bit_off,
            bit_off + bps_usize,
            bit_off + 2 * bps_usize,
            bit_off + 3 * bps_usize,
        ];
        return put_rgb_subbyte(
            ctx,
            raster,
            rect,
            [cp, cp, cp, cp],
            bit_offs,
            px_bit_stride,
            row_bytes,
            has_alpha,
            alpha,
        );
    }

    if !matches!(bps, 8 | 16 | 32) {
        return Err(TiffError::Unsupported(format!(
            "Unsupported RGB BitsPerSample={bps}"
        )));
    }
    let bytes_per_sample = (bps as usize) / 8;
    let pixel_bytes = checked_mul(spp, bytes_per_sample)?;
    let (row_bytes, need_bytes) =
        checked_byte_row_layout(src_stride, w, h, pixel_bytes, pixel_bytes)?;
    check_buf_len(cp, need_bytes, "Truncated source buffer for contiguous RGB")?;

    let a_slice = if has_alpha {
        &cp[3 * bytes_per_sample..]
    } else {
        &[]
    };
    let effective_alpha = if has_alpha { alpha } else { AlphaKind::None };
    put_rgb_rows(
        ctx,
        raster,
        rect,
        [cp, &cp[bytes_per_sample..], &cp[2 * bytes_per_sample..], a_slice],
        row_bytes,
        pixel_bytes,
        effective_alpha,
    )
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
    let spp = check_min_spp(ctx.effective_spp, 4)?;
    if !matches!(bps, 8 | 16) {
        return Err(TiffError::Unsupported(format!(
            "Unsupported CMYK BitsPerSample={bps}"
        )));
    }
    let bytes_per_sample = (bps as usize) / 8;
    let pixel_bytes = checked_mul(spp, bytes_per_sample)?;
    let src_stride = checked_src_stride(&rect)?;
    let (row_bytes, need_bytes) =
        checked_byte_row_layout(src_stride, w, h, pixel_bytes, pixel_bytes)?;
    check_buf_len(cp, need_bytes, "Truncated source buffer for contiguous CMYK")?;

    put_cmyk_rows(
        ctx,
        raster,
        rect,
        [
            cp,
            &cp[bytes_per_sample..],
            &cp[2 * bytes_per_sample..],
            &cp[3 * bytes_per_sample..],
        ],
        row_bytes,
        pixel_bytes,
    )
}

fn put_ycbcr_contig(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    cp: &[u8],
) -> TiffResult<()> {
    let (h_sub, v_sub, x_off, y_off) = check_ycbcr_params(ctx)?;
    let w = rect.w as usize;
    let h = rect.h as usize;

    let src_stride = checked_src_stride(&rect)?;
    let y_count = h_sub * v_sub;
    let mcu_bytes = y_count + 2;
    let mcus_across = checked_add(src_stride, h_sub - 1)? / h_sub;
    let band_bytes = checked_mul(mcus_across, mcu_bytes)?;
    let max_d_band = checked_add(y_off, h - 1)? / v_sub;
    let max_d_mcu = checked_add(x_off, w - 1)? / h_sub;
    let need_bytes = checked_add(
        checked_mul(max_d_band, band_bytes)?,
        checked_mul(checked_add(max_d_mcu, 1)?, mcu_bytes)?,
    )?;
    check_buf_len(cp, need_bytes, "Truncated source buffer for contiguous YCbCr")?;

    let conv = require_ref(ctx.luts.ycbcr_to_rgb.as_deref(), "Missing YCbCrToRgb converter")?;

    for row_idx in 0..h {
        let ry = y_off + row_idx;
        let band = &cp[(ry / v_sub) * band_bytes..];
        let y_row_off = (ry % v_sub) * h_sub;
        let dst_row = rect.try_dst_row_mut(raster, row_idx)?;
        let mut px = 0usize;
        let mut mcu_off = 0usize;
        if x_off > 0 {
            let take = (h_sub - x_off).min(w);
            let cb = band[y_count];
            let cr = band[y_count + 1];
            for k in 0..take {
                let [r, g, b] = conv.ycbcr8_to_rgb8(band[y_row_off + x_off + k], cb, cr);
                dst_row[k] = rgba_pack(r, g, b, 0xff);
            }
            px = take;
            mcu_off = mcu_bytes;
        }
        while px < w {
            let mcu = &band[mcu_off..];
            let cb = mcu[y_count];
            let cr = mcu[y_count + 1];
            let take = h_sub.min(w - px);
            for k in 0..take {
                let [r, g, b] = conv.ycbcr8_to_rgb8(mcu[y_row_off + k], cb, cr);
                dst_row[px + k] = rgba_pack(r, g, b, 0xff);
            }
            px += take;
            mcu_off += mcu_bytes;
        }
    }
    Ok(())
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
    let spp = check_min_spp(ctx.effective_spp, 3)?;
    if !matches!(bps, 8 | 16) {
        return Err(TiffError::Unsupported(format!(
            "Unsupported CIE L*a*b* BitsPerSample={bps}"
        )));
    }
    let bytes_per_sample = (bps as usize) / 8;
    let pixel_bytes = checked_mul(spp, bytes_per_sample)?;
    let src_stride = checked_src_stride(&rect)?;
    let (row_bytes, need_bytes) =
        checked_byte_row_layout(src_stride, w, h, pixel_bytes, pixel_bytes)?;
    check_buf_len(
        cp,
        need_bytes,
        "Truncated source buffer for contiguous CIE L*a*b*",
    )?;

    put_cielab_rows(
        ctx,
        raster,
        rect,
        [cp, &cp[bytes_per_sample..], &cp[2 * bytes_per_sample..]],
        row_bytes,
        pixel_bytes,
    )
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
