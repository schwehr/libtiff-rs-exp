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
    check_buf_len, check_lut_len, check_min_spp, check_ycbcr_params, checked_add,
    checked_byte_row_layout, checked_mul, checked_src_stride, checked_subbyte_offset,
    checked_subbyte_row_layout, put_cielab_rows, put_cmyk_rows, put_gray_32, put_gray_subbyte,
    put_rgb_rows, put_rgb_subbyte, read_u16_ne, require_b16_lut, require_ref, require_ua_lut,
    write_rgba_row_with,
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

fn check_plane_pair(p0: &[u8], pa: &[u8], need: usize, has_alpha: bool) -> TiffResult<()> {
    check_buf_len(p0, need, "Truncated separate gray plane buffer")?;
    if has_alpha {
        check_buf_len(pa, need, "Truncated separate alpha plane buffer")?;
    }
    Ok(())
}

fn resolve_gray_alpha_plane<'a>(planes: SeparatePlanes<'a>, has_alpha: bool) -> &'a [u8] {
    if !has_alpha {
        &[]
    } else if planes.p2.is_empty() && planes.p3.is_empty() {
        // Backward-compatible direct `(gray, alpha, &[], &[])` caller convention.
        planes.p1
    } else {
        // LibTIFF `(p0, p0, p0, pa)` convention used by engine.
        planes.p3
    }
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
    let spp = check_min_spp(ctx.effective_spp, 1)?;
    let has_alpha = spp >= 2 && ctx.meta.alpha != AlphaKind::None;
    let a_plane = resolve_gray_alpha_plane(planes, has_alpha);
    let src_stride = checked_src_stride(&rect)?;

    // Upstream PickSeparateCase handles 8/16-bit separate grayscale via putRGBseparate*
    // on `(p0, p0, p0, pa)` with NO MINISWHITE inversion.
    if ctx.meta.mode == RgbaDecodeMode::LibTiff {
        if !matches!(bps, 8 | 16) {
            return Err(TiffError::Unsupported(format!(
                "Sorry, can not handle separate grayscale image with {bps}-bit samples"
            )));
        }
        let sample_bytes = (bps as usize) / 8;
        let (row_bytes, need) =
            checked_byte_row_layout(src_stride, w, h, sample_bytes, sample_bytes)?;
        check_plane_pair(planes.p0, a_plane, need, has_alpha)?;
        let effective_alpha = if has_alpha {
            ctx.meta.alpha
        } else {
            AlphaKind::None
        };
        return put_rgb_rows(
            ctx,
            raster,
            rect,
            [planes.p0, planes.p0, planes.p0, a_plane],
            row_bytes,
            sample_bytes,
            effective_alpha,
        );
    }

    // Extended mode: full bit-depth support (1, 2, 4, 8, 16, 32) with MINISWHITE inversion.
    let is_white = ctx.effective_photometric == tags::PHOTOMETRIC_MINISWHITE;
    if bps < 8 {
        let bit_off = checked_subbyte_offset(ctx.src_bit_offset, bps)?;
        let (row_bytes, need) =
            checked_subbyte_row_layout(src_stride, w, h, bps as usize, 1, bit_off)?;
        check_plane_pair(planes.p0, a_plane, need, has_alpha)?;
        return put_gray_subbyte(
            ctx,
            raster,
            rect,
            planes.p0,
            has_alpha.then_some(a_plane),
            row_bytes,
            bit_off,
            is_white,
            ctx.meta.alpha,
        );
    }

    if !matches!(bps, 8 | 16 | 32) {
        return Err(TiffError::Unsupported(format!(
            "Unsupported separate grayscale BitsPerSample={bps}"
        )));
    }
    let bytes_per_sample = (bps as usize) / 8;
    let (row_bytes, need) =
        checked_byte_row_layout(src_stride, w, h, bytes_per_sample, bytes_per_sample)?;
    check_plane_pair(planes.p0, a_plane, need, has_alpha)?;

    let effective_alpha = if has_alpha {
        ctx.meta.alpha
    } else {
        AlphaKind::None
    };

    match bps {
        8 => {
            if let Some(m) = ctx.luts.map.as_deref() {
                check_lut_len(m, 256, "Grayscale Map LUT shorter than 256 entries")?;
            }
            let map = ctx.luts.map.as_deref();
            let ua = require_ua_lut(ctx, effective_alpha)?;
            for row_idx in 0..h {
                let off = row_idx * row_bytes;
                let g_row = &planes.p0[off..];
                let a_row = if has_alpha { &a_plane[off..] } else { &[] };
                let dst_row = rect.try_dst_row_mut(raster, row_idx)?;
                write_rgba_row_with(dst_row, effective_alpha, ua, |px| {
                    let g = if let Some(m) = map {
                        m[g_row[px] as usize]
                    } else if is_white {
                        255 - g_row[px]
                    } else {
                        g_row[px]
                    };
                    let a = if has_alpha { a_row[px] } else { 0xff };
                    [g, g, g, a]
                });
            }
            Ok(())
        }
        16 => {
            let b16 = require_b16_lut(ctx)?;
            let ua = require_ua_lut(ctx, effective_alpha)?;
            for row_idx in 0..h {
                let off = row_idx * row_bytes;
                let g_row = &planes.p0[off..];
                let a_row = if has_alpha { &a_plane[off..] } else { &[] };
                let dst_row = rect.try_dst_row_mut(raster, row_idx)?;
                write_rgba_row_with(dst_row, effective_alpha, ua, |px| {
                    let si = px * 2;
                    let mut g = b16[read_u16_ne(&g_row[si..]) as usize];
                    if is_white {
                        g = 255 - g;
                    }
                    let a = if has_alpha {
                        b16[read_u16_ne(&a_row[si..]) as usize]
                    } else {
                        0xff
                    };
                    [g, g, g, a]
                });
            }
            Ok(())
        }
        _ => put_gray_32(
            ctx,
            raster,
            rect,
            planes.p0,
            has_alpha.then_some(a_plane),
            row_bytes,
            4,
            is_white,
            effective_alpha,
        ),
    }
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
    let spp = check_min_spp(ctx.effective_spp, 3)?;
    let has_alpha = spp >= 4 && ctx.meta.alpha != AlphaKind::None;
    let src_stride = checked_src_stride(&rect)?;

    if bps < 8 {
        let bit_off = checked_subbyte_offset(ctx.src_bit_offset, bps)?;
        let bps_usize = bps as usize;
        let (row_bytes, need) =
            checked_subbyte_row_layout(src_stride, w, h, bps_usize, 1, bit_off)?;
        check_planes(planes, [need, need, need, usize::from(has_alpha) * need])?;
        return put_rgb_subbyte(
            ctx,
            raster,
            rect,
            [planes.p0, planes.p1, planes.p2, planes.p3],
            [bit_off; 4],
            bps_usize,
            row_bytes,
            has_alpha,
            ctx.meta.alpha,
        );
    }

    if !matches!(bps, 8 | 16 | 32) {
        return Err(TiffError::Unsupported(format!(
            "Unsupported separate RGB BitsPerSample={bps}"
        )));
    }
    let bytes_per_sample = (bps as usize) / 8;
    let (row_bytes, need) =
        checked_byte_row_layout(src_stride, w, h, bytes_per_sample, bytes_per_sample)?;
    check_planes(planes, [need, need, need, usize::from(has_alpha) * need])?;
    let effective_alpha = if has_alpha {
        ctx.meta.alpha
    } else {
        AlphaKind::None
    };
    put_rgb_rows(
        ctx,
        raster,
        rect,
        [planes.p0, planes.p1, planes.p2, planes.p3],
        row_bytes,
        bytes_per_sample,
        effective_alpha,
    )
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
    check_min_spp(ctx.effective_spp, 4)?;
    if !matches!(bps, 8 | 16) {
        return Err(TiffError::Unsupported(format!(
            "Unsupported separate CMYK BitsPerSample={bps}"
        )));
    }
    let bytes_per_sample = (bps as usize) / 8;
    let src_stride = checked_src_stride(&rect)?;
    let (row_bytes, need) =
        checked_byte_row_layout(src_stride, w, h, bytes_per_sample, bytes_per_sample)?;
    check_planes(planes, [need, need, need, need])?;
    put_cmyk_rows(
        ctx,
        raster,
        rect,
        [planes.p0, planes.p1, planes.p2, planes.p3],
        row_bytes,
        bytes_per_sample,
    )
}

fn put_ycbcr_separate(
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    planes: SeparatePlanes<'_>,
) -> TiffResult<()> {
    let (h_sub, v_sub, x_off, y_off) = check_ycbcr_params(ctx)?;
    let w = rect.w as usize;
    let h = rect.h as usize;

    let y_stride = checked_src_stride(&rect)?;
    let (_, need_y) = checked_byte_row_layout(y_stride, w, h, 1, 1)?;
    let c_stride = checked_add(y_stride, h_sub - 1)? / h_sub;
    let max_cy = checked_add(y_off, h - 1)? / v_sub;
    let max_cx = checked_add(x_off, w - 1)? / h_sub;
    let need_c = checked_add(checked_mul(max_cy, c_stride)?, checked_add(max_cx, 1)?)?;
    check_planes(planes, [need_y, need_c, need_c, 0])?;

    let conv = require_ref(ctx.luts.ycbcr_to_rgb.as_deref(), "Missing YCbCrToRgb converter")?;

    for row_idx in 0..h {
        let y_row = &planes.p0[row_idx * y_stride..];
        let c_row_off = ((y_off + row_idx) / v_sub) * c_stride;
        let cb_row = &planes.p1[c_row_off..];
        let cr_row = &planes.p2[c_row_off..];
        let dst_row = rect.try_dst_row_mut(raster, row_idx)?;
        let mut px = 0usize;
        let mut cx = 0usize;
        if x_off > 0 {
            let take = (h_sub - x_off).min(w);
            let cb = cb_row[0];
            let cr = cr_row[0];
            for k in 0..take {
                let [r, g, b] = conv.ycbcr8_to_rgb8(y_row[k], cb, cr);
                dst_row[k] = rgba_pack(r, g, b, 0xff);
            }
            px = take;
            cx = 1;
        }
        while px < w {
            let cb = cb_row[cx];
            let cr = cr_row[cx];
            let take = h_sub.min(w - px);
            for k in 0..take {
                let [r, g, b] = conv.ycbcr8_to_rgb8(y_row[px + k], cb, cr);
                dst_row[px + k] = rgba_pack(r, g, b, 0xff);
            }
            px += take;
            cx += 1;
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
    check_min_spp(ctx.effective_spp, 3)?;
    if !matches!(bps, 8 | 16) {
        return Err(TiffError::Unsupported(format!(
            "Unsupported separate CIE L*a*b* BitsPerSample={bps}"
        )));
    }
    let bytes_per_sample = (bps as usize) / 8;
    let src_stride = checked_src_stride(&rect)?;
    let (row_bytes, need) =
        checked_byte_row_layout(src_stride, w, h, bytes_per_sample, bytes_per_sample)?;
    check_planes(planes, [need, need, need, 0])?;
    put_cielab_rows(
        ctx,
        raster,
        rect,
        [planes.p0, planes.p1, planes.p2],
        row_bytes,
        bytes_per_sample,
    )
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
