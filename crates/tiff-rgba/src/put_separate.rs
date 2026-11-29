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

//! Separate-plane (`PLANARCONFIG_SEPARATE`) RGBA pixel conversion kernels.

use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags;

use crate::put_contig::{
    check_buf_len, cmyk_to_abgr, lab16_sample_to_signed, lab8_sample_to_signed, premul_pixel,
    read_u16_ne, require_ref, sample32_to_u8, scale_dot_range_u16, scale_dot_range_u8,
    scale_subbyte_to_u8, unpack_subbyte_sample,
};
use crate::types::{rgba_pack, AlphaKind, PutContext, PutRect, RgbaDecodeMode, SeparatePlanes};

fn check_planes(planes: SeparatePlanes<'_>, needs: [usize; 4]) -> TiffResult<()> {
    for (plane, need) in [planes.p0, planes.p1, planes.p2, planes.p3]
        .into_iter()
        .zip(needs)
    {
        if need > 0 {
            check_buf_len(plane, need, "Truncated separate plane buffer")?;
        }
    }
    Ok(())
}

fn put_gray_separate(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    planes: SeparatePlanes<'_>,
) -> TiffResult<()> {
    let w = rect.w as usize;
    let h = rect.h as usize;
    let bps = ctx.effective_bps;
    let spp = ctx.effective_spp as usize;
    let src_stride = ctx.src_stride_pixels as usize;
    let src_x = ctx.src_x as usize;
    let src_y = ctx.src_y as usize;
    let has_alpha = spp >= 2 && ctx.meta.alpha != AlphaKind::None;
    let is_white = ctx.effective_photometric == tags::PHOTOMETRIC_MINISWHITE;
    let ua = ctx.luts.ua_to_aa.as_deref().unwrap_or(&[]);

    if bps < 8 {
        let row_bytes = (src_stride * bps as usize).div_ceil(8);
        let need = (src_y + h - 1) * row_bytes + ((src_x + w) * bps as usize).div_ceil(8);
        check_planes(planes, [need, usize::from(has_alpha) * need, 0, 0])?;
        for row_idx in 0..h {
            let off = (src_y + row_idx) * row_bytes;
            let g_row = &planes.p0[off..];
            let a_row = if has_alpha { &planes.p1[off..] } else { &[] };
            let dst_row = rect.dst_row_mut(raster, row_idx);
            for (px, dst) in dst_row.iter_mut().enumerate() {
                let s = src_x + px;
                let mut g = scale_subbyte_to_u8(unpack_subbyte_sample(g_row, s, bps as usize), bps);
                if is_white {
                    g = 255 - g;
                }
                let a = if has_alpha {
                    scale_subbyte_to_u8(unpack_subbyte_sample(a_row, s, bps as usize), bps)
                } else {
                    0xff
                };
                *dst = premul_pixel(g, g, g, a, ctx.meta.alpha, ua);
            }
        }
        return Ok(());
    }

    let bytes_per_sample = (bps as usize) / 8;
    let row_bytes = src_stride * bytes_per_sample;
    let need = (src_y + h - 1) * row_bytes + (src_x + w) * bytes_per_sample;
    check_planes(planes, [need, usize::from(has_alpha) * need, 0, 0])?;

    for row_idx in 0..h {
        let off = (src_y + row_idx) * row_bytes + src_x * bytes_per_sample;
        let g_row = &planes.p0[off..];
        let a_row = if has_alpha { &planes.p1[off..] } else { &[] };
        let dst_row = rect.dst_row_mut(raster, row_idx);

        match bps {
            8 => {
                let map = ctx.luts.map.as_deref();
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let g = map.map_or(g_row[px], |m| m[g_row[px] as usize]);
                    let a = if has_alpha { a_row[px] } else { 0xff };
                    *dst = premul_pixel(g, g, g, a, ctx.meta.alpha, ua);
                }
            }
            16 => {
                let b16 = require_ref(
                    ctx.luts.bitdepth_16_to_8.as_deref(),
                    "Missing Bitdepth16To8 LUT",
                )?;
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let mut g = b16[read_u16_ne(&g_row[px * 2..]) as usize];
                    if is_white {
                        g = 255 - g;
                    }
                    let a = if has_alpha {
                        b16[read_u16_ne(&a_row[px * 2..]) as usize]
                    } else {
                        0xff
                    };
                    *dst = premul_pixel(g, g, g, a, ctx.meta.alpha, ua);
                }
            }
            32 => {
                let sf = ctx.meta.sampleformat;
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let mut g = sample32_to_u8(&g_row[px * 4..], sf);
                    if is_white {
                        g = 255 - g;
                    }
                    let a = if has_alpha {
                        sample32_to_u8(&a_row[px * 4..], sf)
                    } else {
                        0xff
                    };
                    *dst = premul_pixel(g, g, g, a, ctx.meta.alpha, ua);
                }
            }
            _ => {
                return Err(TiffError::Unsupported(format!(
                    "Unsupported separate grayscale BitsPerSample={bps}"
                )));
            }
        }
    }
    Ok(())
}

fn put_rgb_separate(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    planes: SeparatePlanes<'_>,
) -> TiffResult<()> {
    let w = rect.w as usize;
    let h = rect.h as usize;
    let bps = ctx.effective_bps;
    let spp = ctx.effective_spp as usize;
    let src_stride = ctx.src_stride_pixels as usize;
    let src_x = ctx.src_x as usize;
    let src_y = ctx.src_y as usize;
    let has_alpha = spp >= 4 && ctx.meta.alpha != AlphaKind::None;
    let ua = ctx.luts.ua_to_aa.as_deref().unwrap_or(&[]);

    if bps < 8 {
        let row_bytes = (src_stride * bps as usize).div_ceil(8);
        let need = (src_y + h - 1) * row_bytes + ((src_x + w) * bps as usize).div_ceil(8);
        check_planes(planes, [need, need, need, usize::from(has_alpha) * need])?;
        for row_idx in 0..h {
            let off = (src_y + row_idx) * row_bytes;
            let r_row = &planes.p0[off..];
            let g_row = &planes.p1[off..];
            let b_row = &planes.p2[off..];
            let a_row = if has_alpha { &planes.p3[off..] } else { &[] };
            let dst_row = rect.dst_row_mut(raster, row_idx);
            for (px, dst) in dst_row.iter_mut().enumerate() {
                let s = src_x + px;
                let r = scale_subbyte_to_u8(unpack_subbyte_sample(r_row, s, bps as usize), bps);
                let g = scale_subbyte_to_u8(unpack_subbyte_sample(g_row, s, bps as usize), bps);
                let b = scale_subbyte_to_u8(unpack_subbyte_sample(b_row, s, bps as usize), bps);
                let a = if has_alpha {
                    scale_subbyte_to_u8(unpack_subbyte_sample(a_row, s, bps as usize), bps)
                } else {
                    0xff
                };
                *dst = premul_pixel(r, g, b, a, ctx.meta.alpha, ua);
            }
        }
        return Ok(());
    }

    let bytes_per_sample = (bps as usize) / 8;
    let row_bytes = src_stride * bytes_per_sample;
    let need = (src_y + h - 1) * row_bytes + (src_x + w) * bytes_per_sample;
    check_planes(planes, [need, need, need, usize::from(has_alpha) * need])?;

    for row_idx in 0..h {
        let off = (src_y + row_idx) * row_bytes + src_x * bytes_per_sample;
        let r_row = &planes.p0[off..];
        let g_row = &planes.p1[off..];
        let b_row = &planes.p2[off..];
        let a_row = if has_alpha { &planes.p3[off..] } else { &[] };
        let dst_row = rect.dst_row_mut(raster, row_idx);

        match bps {
            8 => {
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let a = if has_alpha { a_row[px] } else { 0xff };
                    *dst = premul_pixel(r_row[px], g_row[px], b_row[px], a, ctx.meta.alpha, ua);
                }
            }
            16 => {
                let b16 = require_ref(
                    ctx.luts.bitdepth_16_to_8.as_deref(),
                    "Missing Bitdepth16To8 LUT",
                )?;
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let si = px * 2;
                    let r = b16[read_u16_ne(&r_row[si..]) as usize];
                    let g = b16[read_u16_ne(&g_row[si..]) as usize];
                    let b = b16[read_u16_ne(&b_row[si..]) as usize];
                    let a = if has_alpha {
                        b16[read_u16_ne(&a_row[si..]) as usize]
                    } else {
                        0xff
                    };
                    *dst = premul_pixel(r, g, b, a, ctx.meta.alpha, ua);
                }
            }
            32 => {
                let sf = ctx.meta.sampleformat;
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let si = px * 4;
                    let r = sample32_to_u8(&r_row[si..], sf);
                    let g = sample32_to_u8(&g_row[si..], sf);
                    let b = sample32_to_u8(&b_row[si..], sf);
                    let a = if has_alpha {
                        sample32_to_u8(&a_row[si..], sf)
                    } else {
                        0xff
                    };
                    *dst = premul_pixel(r, g, b, a, ctx.meta.alpha, ua);
                }
            }
            _ => {
                return Err(TiffError::Unsupported(format!(
                    "Unsupported separate RGB BitsPerSample={bps}"
                )));
            }
        }
    }
    Ok(())
}

fn put_cmyk_separate(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    planes: SeparatePlanes<'_>,
) -> TiffResult<()> {
    let w = rect.w as usize;
    let h = rect.h as usize;
    let bps = ctx.effective_bps;
    let src_stride = ctx.src_stride_pixels as usize;
    let src_x = ctx.src_x as usize;
    let src_y = ctx.src_y as usize;
    let bytes_per_sample = (bps as usize) / 8;
    let row_bytes = src_stride * bytes_per_sample;
    let need = (src_y + h - 1) * row_bytes + (src_x + w) * bytes_per_sample;
    check_planes(planes, [need, need, need, need])?;

    let extended = ctx.meta.mode == RgbaDecodeMode::Extended;
    for row_idx in 0..h {
        let off = (src_y + row_idx) * row_bytes + src_x * bytes_per_sample;
        let c_row = &planes.p0[off..];
        let m_row = &planes.p1[off..];
        let y_row = &planes.p2[off..];
        let k_row = &planes.p3[off..];
        let dst_row = rect.dst_row_mut(raster, row_idx);

        match bps {
            8 => {
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let c = scale_dot_range_u8(c_row[px], ctx.meta.dot_range, extended);
                    let m = scale_dot_range_u8(m_row[px], ctx.meta.dot_range, extended);
                    let y = scale_dot_range_u8(y_row[px], ctx.meta.dot_range, extended);
                    let k = scale_dot_range_u8(k_row[px], ctx.meta.dot_range, extended);
                    *dst = cmyk_to_abgr(c, m, y, k);
                }
            }
            16 => {
                let b16 = require_ref(
                    ctx.luts.bitdepth_16_to_8.as_deref(),
                    "Missing Bitdepth16To8 LUT",
                )?;
                for (px, dst) in dst_row.iter_mut().enumerate() {
                    let si = px * 2;
                    let c = scale_dot_range_u16(read_u16_ne(&c_row[si..]), ctx.meta.dot_range, b16);
                    let m = scale_dot_range_u16(read_u16_ne(&m_row[si..]), ctx.meta.dot_range, b16);
                    let y = scale_dot_range_u16(read_u16_ne(&y_row[si..]), ctx.meta.dot_range, b16);
                    let k = scale_dot_range_u16(read_u16_ne(&k_row[si..]), ctx.meta.dot_range, b16);
                    *dst = cmyk_to_abgr(c, m, y, k);
                }
            }
            _ => {
                return Err(TiffError::Unsupported(format!(
                    "Unsupported separate CMYK BitsPerSample={bps}"
                )));
            }
        }
    }
    Ok(())
}

fn put_ycbcr_separate(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    planes: SeparatePlanes<'_>,
) -> TiffResult<()> {
    let w = rect.w as usize;
    let h = rect.h as usize;
    let src_stride = ctx.src_stride_pixels as usize;
    let [hs, vs] = ctx.meta.ycbcr_subsampling;
    let h_sub = hs as usize;
    let v_sub = vs as usize;
    let x_start = ctx.src_x as usize;
    let y_start = ctx.src_y as usize;

    let need_y = (y_start + h - 1) * src_stride + x_start + w;
    let c_stride = src_stride.div_ceil(h_sub);
    let need_c = ((y_start + h - 1) / v_sub) * c_stride + ((x_start + w - 1) / h_sub) + 1;
    check_planes(planes, [need_y, need_c, need_c, 0])?;

    let conv = require_ref(ctx.luts.ycbcr_to_rgb.as_deref(), "Missing YCbCrToRgb converter")?;

    for row_idx in 0..h {
        let y_row = &planes.p0[(y_start + row_idx) * src_stride..];
        let c_row_off = ((y_start + row_idx) / v_sub) * c_stride;
        let cb_row = &planes.p1[c_row_off..];
        let cr_row = &planes.p2[c_row_off..];
        let dst_row = rect.dst_row_mut(raster, row_idx);
        for (px, dst) in dst_row.iter_mut().enumerate() {
            let sx = x_start + px;
            let cx = sx / h_sub;
            let [r, g, b] = conv.ycbcr8_to_rgb8(y_row[sx], cb_row[cx], cr_row[cx]);
            *dst = rgba_pack(r, g, b, 0xff);
        }
    }
    Ok(())
}

fn put_cielab_separate(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    planes: SeparatePlanes<'_>,
) -> TiffResult<()> {
    let w = rect.w as usize;
    let h = rect.h as usize;
    let bps = ctx.effective_bps;
    let src_stride = ctx.src_stride_pixels as usize;
    let src_x = ctx.src_x as usize;
    let src_y = ctx.src_y as usize;
    let bytes_per_sample = (bps as usize) / 8;
    let row_bytes = src_stride * bytes_per_sample;
    let need = (src_y + h - 1) * row_bytes + (src_x + w) * bytes_per_sample;
    check_planes(planes, [need, need, need, 0])?;

    let conv = require_ref(
        ctx.luts.cielab_to_rgb.as_deref(),
        "Missing CieLabToRgb converter",
    )?;

    for row_idx in 0..h {
        let off = (src_y + row_idx) * row_bytes + src_x * bytes_per_sample;
        let l_row = &planes.p0[off..];
        let a_row = &planes.p1[off..];
        let b_row = &planes.p2[off..];
        let dst_row = rect.dst_row_mut(raster, row_idx);
        for (px, dst) in dst_row.iter_mut().enumerate() {
            let (x, y, z) = if bps == 8 {
                let l = l_row[px] as u32;
                let a = lab8_sample_to_signed(a_row[px], ctx.effective_photometric);
                let b = lab8_sample_to_signed(b_row[px], ctx.effective_photometric);
                conv.cielab_to_xyz(l, a, b)
            } else {
                let si = px * 2;
                let l = read_u16_ne(&l_row[si..]) as u32;
                let a = lab16_sample_to_signed(
                    read_u16_ne(&a_row[si..]),
                    ctx.effective_photometric,
                );
                let b = lab16_sample_to_signed(
                    read_u16_ne(&b_row[si..]),
                    ctx.effective_photometric,
                );
                conv.cielab16_to_xyz(l, a, b)
            };
            let (r, g, b) = conv.xyz_to_rgb(x, y, z);
            *dst = rgba_pack(r as u8, g as u8, b as u8, 0xff);
        }
    }
    Ok(())
}

/// Default [`crate::RgbaPutSink::put_separate`] implementation.
pub fn put_separate_default(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    planes: SeparatePlanes<'_>,
) -> TiffResult<()> {
    if rect.w == 0 || rect.h == 0 {
        return Ok(());
    }
    match ctx.effective_photometric {
        tags::PHOTOMETRIC_MINISWHITE | tags::PHOTOMETRIC_MINISBLACK => {
            put_gray_separate(ctx, raster, rect, planes)
        }
        tags::PHOTOMETRIC_RGB => put_rgb_separate(ctx, raster, rect, planes),
        tags::PHOTOMETRIC_SEPARATED => put_cmyk_separate(ctx, raster, rect, planes),
        tags::PHOTOMETRIC_YCBCR => put_ycbcr_separate(ctx, raster, rect, planes),
        tags::PHOTOMETRIC_CIELAB | tags::PHOTOMETRIC_ICCLAB | tags::PHOTOMETRIC_ITULAB => {
            put_cielab_separate(ctx, raster, rect, planes)
        }
        other => Err(TiffError::Unsupported(format!(
            "Unsupported separate-plane photometric {other}"
        ))),
    }
}
