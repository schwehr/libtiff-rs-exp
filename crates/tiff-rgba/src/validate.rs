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

//! Tag validation (`TIFFRGBAImageOK`) and RGBA state setup (`TIFFRGBAImageBegin`).

use std::borrow::Cow;
use std::mem::size_of;

use tiff_codecs::TiffPipeline;
use tiff_core::color::{CieLabToRgb, TiffDisplay, YCbCrToRgb, D50_X0, D50_Y0, D50_Z0};
use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::tags;
use tiff_io::{CodecFactory, TagValue};

use crate::types::{
    cached_bitdepth_16_to_8, cached_ua_to_aa, try_alloc_tracked_vec, try_build_bw_maps, AlphaKind,
    Orientation, RgbaDecodeMode, RgbaImageMeta, RgbaLuts,
};

const DEFAULT_YCBCR_COEFFS: [f32; 3] = [0.299, 0.587, 0.114];
const DEFAULT_REF_BLACK_WHITE: [f32; 6] = [0.0, 255.0, 128.0, 255.0, 128.0, 255.0];
const RBW_MIN: f32 = (-0x7FFF_FFFFi32 + 128) as f32;
const RBW_MAX: f32 = 0x7FFF_FFFFi32 as f32;

/// Snapshot of caller `TiffPipeline` fields mutated by `Begin` so `End` / error paths can
/// restore clean read-mode state even on `"r+"` handles.
#[derive(Debug, Clone, Default)]
pub(crate) struct PipeRestoreState {
    was_dirty: bool,
    mutated_sgilog: bool,
    mutated_jpeg: bool,
    prev_bps: Option<TagValue>,
    prev_sf: Option<TagValue>,
    prev_sgilog: Option<TagValue>,
    prev_jpeg: Option<TagValue>,
}

impl PipeRestoreState {
    fn capture(pipe: &TiffPipeline) -> Self {
        let dir = pipe.doc().current_dir();
        Self {
            was_dirty: dir.is_dirty(),
            mutated_sgilog: false,
            mutated_jpeg: false,
            prev_bps: dir.get_field(tags::TIFFTAG_BITSPERSAMPLE).cloned(),
            prev_sf: dir.get_field(tags::TIFFTAG_SAMPLEFORMAT).cloned(),
            prev_sgilog: pipe
                .get_field(tags::TIFFTAG_SGILOGDATAFMT)
                .map(Cow::into_owned),
            prev_jpeg: pipe
                .get_field(tags::TIFFTAG_JPEGCOLORMODE)
                .map(Cow::into_owned),
        }
    }

    pub(crate) fn restore(&mut self, pipe: &mut TiffPipeline) {
        if !self.mutated_sgilog && !self.mutated_jpeg {
            return;
        }
        if self.mutated_sgilog {
            if let Some(v) = self.prev_sgilog.take() {
                let _ = pipe.set_field(tags::TIFFTAG_SGILOGDATAFMT, v);
            } else {
                let _ = pipe.unset_field(tags::TIFFTAG_SGILOGDATAFMT);
            }
            if let Some(v) = self.prev_bps.take() {
                let _ = pipe.set_field(tags::TIFFTAG_BITSPERSAMPLE, v);
            }
            if let Some(v) = self.prev_sf.take() {
                let _ = pipe.set_field(tags::TIFFTAG_SAMPLEFORMAT, v);
            }
            self.mutated_sgilog = false;
        }
        if self.mutated_jpeg {
            if let Some(v) = self.prev_jpeg.take() {
                let _ = pipe.set_field(tags::TIFFTAG_JPEGCOLORMODE, v);
            } else {
                let _ = pipe.unset_field(tags::TIFFTAG_JPEGCOLORMODE);
            }
            self.mutated_jpeg = false;
        }
        if !self.was_dirty {
            if let Ok(doc) = pipe.doc_mut() {
                doc.set_dir_dirty(false);
            }
        }
    }
}

/// Internal configured state returned by [`setup_rgba_image`].
pub(crate) struct SetupResult {
    pub meta: RgbaImageMeta,
    pub luts: RgbaLuts,
    pub rows_per_strip: u32,
    pub tile_width: u32,
    pub tile_length: u32,
    pub is_tiled: bool,
    pub fill_order: u16,
    pub tracked_lut_bytes: usize,
    pub restore: PipeRestoreState,
}

#[derive(Debug, Clone, Copy)]
struct ParsedTags {
    width: u32,
    height: u32,
    compression: u16,
    bitspersample: u16,
    sampleformat: u16,
    samplesperpixel: u16,
    photometric: u16,
    planarconfig: u16,
    fill_order: u16,
    ink_set: u16,
    ycbcr_subsampling: [u16; 2],
    dot_range: [u16; 2],
    orientation: Orientation,
    unknown_orient_raw: Option<u16>,
    first_extra_sample: Option<u16>,
    extra_count: usize,
    color_channels: usize,
    is_tiled: bool,
    rows_per_strip: u32,
    tile_width: u32,
    tile_length: u32,
}

fn read_u16_field_defaulted(pipe: &TiffPipeline, tag: u32, fallback: u16) -> u16 {
    pipe.get_field_defaulted(tag)
        .and_then(|v| {
            v.as_u16()
                .or_else(|| v.as_u16_slice().and_then(|s| s.first().copied()))
        })
        .unwrap_or(fallback)
}

fn read_u32_field(pipe: &TiffPipeline, tag: u32) -> Option<u32> {
    pipe.get_field(tag).and_then(|v| v.as_u32())
}

fn read_u16_pair_defaulted(pipe: &TiffPipeline, tag: u32, fallback: [u16; 2]) -> [u16; 2] {
    pipe.get_field_defaulted(tag)
        .and_then(|val| val.as_u16_slice().filter(|s| s.len() >= 2).map(|s| [s[0], s[1]]))
        .unwrap_or(fallback)
}

pub(crate) fn tag_value_to_f32_array<const N: usize>(val: &TagValue) -> Option<[f32; N]> {
    let mut out = [0.0_f32; N];
    match val {
        TagValue::Float(v) if v.len() >= N => {
            out.copy_from_slice(&v[..N]);
            Some(out)
        }
        TagValue::Double(v) if v.len() >= N => {
            for (dst, &x) in out.iter_mut().zip(&v[..N]) {
                *dst = x as f32;
            }
            Some(out)
        }
        TagValue::Rational(v) if v.len() >= N => {
            for (dst, &(num, den)) in out.iter_mut().zip(&v[..N]) {
                *dst = if den == 0 {
                    0.0
                } else {
                    (num as f64 / den as f64) as f32
                };
            }
            Some(out)
        }
        TagValue::Short(v) if v.len() >= N => {
            for (dst, &x) in out.iter_mut().zip(&v[..N]) {
                *dst = x as f32;
            }
            Some(out)
        }
        TagValue::Long(v) if v.len() >= N => {
            for (dst, &x) in out.iter_mut().zip(&v[..N]) {
                *dst = x as f32;
            }
            Some(out)
        }
        TagValue::SLong(v) if v.len() >= N => {
            for (dst, &x) in out.iter_mut().zip(&v[..N]) {
                *dst = x as f32;
            }
            Some(out)
        }
        _ => None,
    }
}

fn read_f32_array<const N: usize>(pipe: &TiffPipeline, tag: u32, fallback: [f32; N]) -> [f32; N] {
    pipe.get_field_defaulted(tag)
        .and_then(|val| tag_value_to_f32_array::<N>(&val))
        .unwrap_or(fallback)
}

const fn is_ccitt_compression(compression: u16) -> bool {
    matches!(
        compression,
        tags::COMPRESSION_CCITTFAX3
            | tags::COMPRESSION_CCITTFAX4
            | tags::COMPRESSION_CCITTRLE
            | tags::COMPRESSION_CCITTRLEW
    )
}

fn parse_tags(pipe: &TiffPipeline, for_begin: bool) -> Result<ParsedTags, String> {
    let width = read_u32_field(pipe, tags::TIFFTAG_IMAGEWIDTH).unwrap_or(0);
    let height = read_u32_field(pipe, tags::TIFFTAG_IMAGELENGTH).unwrap_or(0);
    if width == 0 || height == 0 {
        return Err("Invalid image dimensions: width and height must be non-zero".to_string());
    }

    let compression = read_u16_field_defaulted(pipe, tags::TIFFTAG_COMPRESSION, tags::COMPRESSION_NONE);
    let bitspersample = read_u16_field_defaulted(pipe, tags::TIFFTAG_BITSPERSAMPLE, 1);
    let sampleformat =
        read_u16_field_defaulted(pipe, tags::TIFFTAG_SAMPLEFORMAT, tags::SAMPLEFORMAT_UINT);
    let samplesperpixel = read_u16_field_defaulted(pipe, tags::TIFFTAG_SAMPLESPERPIXEL, 1);
    if samplesperpixel == 0 {
        return Err("Invalid SamplesPerPixel=0".to_string());
    }

    let extra_val = pipe.get_field_defaulted(tags::TIFFTAG_EXTRASAMPLES);
    let extra_slice = extra_val
        .as_deref()
        .and_then(|v| v.as_u16_slice())
        .unwrap_or(&[]);
    let (extra_count, first_extra_sample) = (extra_slice.len(), extra_slice.first().copied());
    if extra_count >= usize::from(samplesperpixel) {
        return Err(format!(
            "Invalid ExtraSamples count {extra_count} for SamplesPerPixel={samplesperpixel}"
        ));
    }
    let color_channels = usize::from(samplesperpixel) - extra_count;

    let photometric = match pipe.get_field(tags::TIFFTAG_PHOTOMETRIC).and_then(|v| v.as_u16()) {
        Some(p) => p,
        None => match color_channels {
            1 => {
                if for_begin && is_ccitt_compression(compression) {
                    tags::PHOTOMETRIC_MINISWHITE
                } else {
                    tags::PHOTOMETRIC_MINISBLACK
                }
            }
            3 => tags::PHOTOMETRIC_RGB,
            _ => {
                return Err("Missing needed PhotometricInterpretation tag".to_string());
            }
        },
    };

    let planarconfig =
        read_u16_field_defaulted(pipe, tags::TIFFTAG_PLANARCONFIG, tags::PLANARCONFIG_CONTIG);
    let fill_order = pipe.doc().codec_snapshot().fill_order;
    let ink_set = read_u16_field_defaulted(pipe, tags::TIFFTAG_INKSET, tags::INKSET_CMYK);
    let ycbcr_subsampling =
        read_u16_pair_defaulted(pipe, tags::TIFFTAG_YCBCRSUBSAMPLING, [2, 2]);
    let dot_max = if bitspersample >= 16 { 65535 } else { 255 };
    let dot_range = read_u16_pair_defaulted(pipe, tags::TIFFTAG_DOTRANGE, [0, dot_max]);

    let orient_raw =
        read_u16_field_defaulted(pipe, tags::TIFFTAG_ORIENTATION, tags::ORIENTATION_TOPLEFT);
    let (orientation, unknown_orient_raw) = match Orientation::from_u16(orient_raw) {
        Some(o) => (o, None),
        None => (Orientation::TopLeft, Some(orient_raw)),
    };

    let is_tiled = pipe.doc().is_tiled();
    let (rows_per_strip, tile_width, tile_length) = if is_tiled {
        let tw = read_u32_field(pipe, tags::TIFFTAG_TILEWIDTH).unwrap_or(0);
        let tl = read_u32_field(pipe, tags::TIFFTAG_TILELENGTH).unwrap_or(0);
        if tw == 0 || tl == 0 {
            return Err("Invalid tile dimensions: TileWidth and TileLength must be non-zero".to_string());
        }
        (0, tw, tl)
    } else {
        let raw_rps = pipe
            .get_field_defaulted(tags::TIFFTAG_ROWSPERSTRIP)
            .and_then(|v| v.as_u32())
            .unwrap_or(0);
        if raw_rps == 0 {
            return Err("Invalid strip geometry: RowsPerStrip must be non-zero".to_string());
        }
        (raw_rps.min(height).max(1), 0, 0)
    };

    Ok(ParsedTags {
        width,
        height,
        compression,
        bitspersample,
        sampleformat,
        samplesperpixel,
        photometric,
        planarconfig,
        fill_order,
        ink_set,
        ycbcr_subsampling,
        dot_range,
        orientation,
        unknown_orient_raw,
        first_extra_sample,
        extra_count,
        color_channels,
        is_tiled,
        rows_per_strip,
        tile_width,
        tile_length,
    })
}

fn is_supported_ycbcr_subsampling(sub: [u16; 2]) -> bool {
    matches!(
        (sub[0], sub[1]),
        (1, 1) | (1, 2) | (2, 1) | (2, 2) | (4, 1) | (4, 2) | (4, 4)
    )
}

fn is_sgilog_log(compression: u16, photometric: u16) -> bool {
    matches!(
        compression,
        tags::COMPRESSION_SGILOG | tags::COMPRESSION_SGILOG24
    ) && matches!(
        photometric,
        tags::PHOTOMETRIC_LOGL | tags::PHOTOMETRIC_LOGLUV
    )
}

fn validate_common_tags(
    pipe: &TiffPipeline,
    t: &ParsedTags,
    mode: RgbaDecodeMode,
) -> Result<(), String> {
    let codec_ok = pipe
        .registry()
        .find_codec(t.compression)
        .is_some_and(|info| info.is_configured);
    if !codec_ok {
        return Err(format!("Compression scheme {} is not supported", t.compression));
    }

    let bps_ok = match mode {
        RgbaDecodeMode::LibTiff => matches!(t.bitspersample, 1 | 2 | 4 | 8 | 16),
        RgbaDecodeMode::Extended => matches!(t.bitspersample, 1 | 2 | 4 | 8 | 16 | 32),
    };
    if !bps_ok {
        return Err(format!(
            "Sorry, can not handle images with {}-bit samples",
            t.bitspersample
        ));
    }

    if mode == RgbaDecodeMode::LibTiff && t.sampleformat == tags::SAMPLEFORMAT_IEEEFP {
        return Err("Sorry, can not handle images with IEEE floating-point samples".to_string());
    }
    if !matches!(
        t.sampleformat,
        tags::SAMPLEFORMAT_UINT
            | tags::SAMPLEFORMAT_INT
            | tags::SAMPLEFORMAT_IEEEFP
            | tags::SAMPLEFORMAT_VOID
            | tags::SAMPLEFORMAT_COMPLEXINT
            | tags::SAMPLEFORMAT_COMPLEXIEEEFP
    ) {
        return Err(format!(
            "Sorry, can not handle images with SampleFormat={}",
            t.sampleformat
        ));
    }
    if t.bitspersample == 32
        && !matches!(
            t.sampleformat,
            tags::SAMPLEFORMAT_UINT | tags::SAMPLEFORMAT_INT | tags::SAMPLEFORMAT_IEEEFP
        )
    {
        return Err(format!(
            "Sorry, can not handle 32-bit images with SampleFormat={}",
            t.sampleformat
        ));
    }

    if !matches!(
        t.planarconfig,
        tags::PLANARCONFIG_CONTIG | tags::PLANARCONFIG_SEPARATE
    ) {
        return Err(format!(
            "Invalid PlanarConfiguration={}",
            t.planarconfig
        ));
    }

    let is_contig = t.planarconfig == tags::PLANARCONFIG_CONTIG || t.samplesperpixel == 1;

    match t.photometric {
        tags::PHOTOMETRIC_MINISWHITE | tags::PHOTOMETRIC_MINISBLACK => {
            if is_contig && t.samplesperpixel != 1 && t.bitspersample < 8 {
                return Err(format!(
                    "Sorry, can not handle image with PhotometricInterpretation={}, SamplesPerPixel={} and BitsPerSample={}",
                    t.photometric, t.samplesperpixel, t.bitspersample
                ));
            }
        }
        tags::PHOTOMETRIC_YCBCR => {
            if t.samplesperpixel != 3 {
                return Err(format!(
                    "Sorry, can not handle YCbCr image with SamplesPerPixel={}",
                    t.samplesperpixel
                ));
            }
            if mode == RgbaDecodeMode::Extended && t.bitspersample != 8 {
                return Err(format!(
                    "Sorry, can not handle YCbCr image with {}-bit samples",
                    t.bitspersample
                ));
            }
        }
        tags::PHOTOMETRIC_RGB => {
            if t.color_channels < 3 {
                return Err(format!(
                    "Sorry, can not handle RGB image with ColorChannels={}",
                    t.color_channels
                ));
            }
        }
        tags::PHOTOMETRIC_PALETTE => {
            if is_contig && t.samplesperpixel != 1 && t.bitspersample < 8 {
                return Err(format!(
                    "Sorry, can not handle image with PhotometricInterpretation=3, SamplesPerPixel={} and BitsPerSample={}",
                    t.samplesperpixel, t.bitspersample
                ));
            }
            if mode == RgbaDecodeMode::Extended && !is_contig {
                return Err("Sorry, can not handle Palette image with separate planes".to_string());
            }
            if !matches!(t.bitspersample, 1 | 2 | 4 | 8 | 16) {
                return Err(format!(
                    "Sorry, can not handle Palette image with {}-bit samples",
                    t.bitspersample
                ));
            }
        }
        tags::PHOTOMETRIC_SEPARATED => {
            if t.ink_set != tags::INKSET_CMYK {
                return Err(format!(
                    "Sorry, can not handle separated image with InkSet={}",
                    t.ink_set
                ));
            }
            if t.samplesperpixel < 4 {
                return Err(format!(
                    "Sorry, can not handle separated image with SamplesPerPixel={}",
                    t.samplesperpixel
                ));
            }
            if mode == RgbaDecodeMode::Extended && !matches!(t.bitspersample, 8 | 16) {
                return Err(format!(
                    "Sorry, can not handle separated image with {}-bit samples",
                    t.bitspersample
                ));
            }
        }
        tags::PHOTOMETRIC_LOGL => {
            if t.compression != tags::COMPRESSION_SGILOG {
                return Err(format!(
                    "Sorry, LogL data must have Compression={}",
                    tags::COMPRESSION_SGILOG
                ));
            }
            if t.planarconfig != tags::PLANARCONFIG_CONTIG || t.samplesperpixel != 1 {
                return Err("Sorry, can not handle LogL image with separate planes".to_string());
            }
        }
        tags::PHOTOMETRIC_LOGLUV => {
            if !matches!(
                t.compression,
                tags::COMPRESSION_SGILOG | tags::COMPRESSION_SGILOG24
            ) {
                return Err(format!(
                    "Sorry, LogLuv data must have Compression={} or {}",
                    tags::COMPRESSION_SGILOG,
                    tags::COMPRESSION_SGILOG24
                ));
            }
            if t.planarconfig != tags::PLANARCONFIG_CONTIG {
                return Err("Sorry, can not handle LogLuv image with separate planes".to_string());
            }
            if t.samplesperpixel != 3 || t.color_channels != 3 {
                return Err(format!(
                    "Sorry, can not handle LogLuv image with SamplesPerPixel={} and ColorChannels={}",
                    t.samplesperpixel, t.color_channels
                ));
            }
        }
        tags::PHOTOMETRIC_CIELAB => {
            if t.color_channels != 3
                || t.samplesperpixel != 3
                || !matches!(t.bitspersample, 8 | 16)
            {
                return Err(format!(
                    "Sorry, can not handle CIE L*a*b* image with SamplesPerPixel={} and BitsPerSample={}",
                    t.samplesperpixel, t.bitspersample
                ));
            }
        }
        tags::PHOTOMETRIC_ICCLAB | tags::PHOTOMETRIC_ITULAB if mode == RgbaDecodeMode::Extended => {
            if t.color_channels != 3
                || t.samplesperpixel != 3
                || !matches!(t.bitspersample, 8 | 16)
            {
                return Err(format!(
                    "Sorry, can not handle Lab image with SamplesPerPixel={} and BitsPerSample={}",
                    t.samplesperpixel, t.bitspersample
                ));
            }
        }
        other => {
            return Err(format!(
                "Sorry, can not handle image with PhotometricInterpretation={other}"
            ));
        }
    }

    Ok(())
}

/// Checks whether `pipe` can be decoded into RGBA with strict LibTIFF 4.7.2 rules.
pub fn rgba_image_ok(pipe: &TiffPipeline) -> Result<(), String> {
    rgba_image_ok_with_mode(pipe, RgbaDecodeMode::LibTiff)
}

/// Checks whether `pipe` can be decoded into RGBA under `mode`.
pub fn rgba_image_ok_with_mode(pipe: &TiffPipeline, mode: RgbaDecodeMode) -> Result<(), String> {
    let parsed = parse_tags(pipe, false)?;
    validate_common_tags(pipe, &parsed, mode)
}

fn validate_begin_constraints(
    t: &ParsedTags,
    effective_photometric: u16,
    effective_bps: u16,
    is_contig: bool,
    mode: RgbaDecodeMode,
) -> Result<(), String> {
    match effective_photometric {
        tags::PHOTOMETRIC_PALETTE => {
            if !is_contig {
                return Err("Sorry, can not handle Palette image with separate planes".to_string());
            }
            if mode == RgbaDecodeMode::LibTiff && effective_bps == 16 {
                return Err("Sorry, can not handle 16-bit Palette image".to_string());
            }
        }
        tags::PHOTOMETRIC_MINISWHITE | tags::PHOTOMETRIC_MINISBLACK => {
            if !is_contig && mode == RgbaDecodeMode::LibTiff && !matches!(effective_bps, 8 | 16) {
                return Err(format!(
                    "Sorry, can not handle separate grayscale image with {effective_bps}-bit samples"
                ));
            }
        }
        tags::PHOTOMETRIC_RGB => {
            if mode == RgbaDecodeMode::LibTiff {
                if !is_contig && !matches!(effective_bps, 8 | 16) {
                    return Err(format!(
                        "Sorry, can not handle separate RGB image with {effective_bps}-bit samples"
                    ));
                }
                if is_contig && effective_bps < 8 {
                    return Err(format!(
                        "Sorry, can not handle RGB image with {effective_bps}-bit samples"
                    ));
                }
            }
        }
        tags::PHOTOMETRIC_SEPARATED => {
            if mode == RgbaDecodeMode::LibTiff {
                if effective_bps != 8 {
                    return Err(format!(
                        "Sorry, can not handle separated image with {effective_bps}-bit samples"
                    ));
                }
                if !is_contig && t.samplesperpixel > 4 {
                    return Err(format!(
                        "Sorry, can not handle separate separated image with SamplesPerPixel={}",
                        t.samplesperpixel
                    ));
                }
            }
        }
        tags::PHOTOMETRIC_YCBCR => {
            if effective_bps != 8 {
                return Err(format!(
                    "Sorry, can not handle YCbCr image with {effective_bps}-bit samples"
                ));
            }
            if !is_supported_ycbcr_subsampling(t.ycbcr_subsampling) {
                return Err(format!(
                    "Sorry, can not handle YCbCr image with subsampling ({},{})",
                    t.ycbcr_subsampling[0], t.ycbcr_subsampling[1]
                ));
            }
            if is_contig
                && (t.width < u32::from(t.ycbcr_subsampling[0])
                    || t.height < u32::from(t.ycbcr_subsampling[1]))
            {
                return Err(format!(
                    "YCbCr subsampling ({},{}) incompatible with image size {}x{}",
                    t.ycbcr_subsampling[0], t.ycbcr_subsampling[1], t.width, t.height
                ));
            }
            if mode == RgbaDecodeMode::LibTiff && !is_contig && t.ycbcr_subsampling != [1, 1] {
                return Err(
                    "Sorry, can not handle YCbCr image with separate planes and subsampling"
                        .to_string(),
                );
            }
        }
        tags::PHOTOMETRIC_CIELAB if mode == RgbaDecodeMode::LibTiff && !is_contig => {
            return Err("Sorry, can not handle CIE L*a*b* image with separate planes".to_string());
        }
        _ => {}
    }
    Ok(())
}

fn validate_ycbcr_params(pipe: &TiffPipeline) -> Result<([f32; 3], [f32; 6]), String> {
    let coeffs = read_f32_array(pipe, tags::TIFFTAG_YCBCRCOEFFICIENTS, DEFAULT_YCBCR_COEFFS);
    if coeffs.iter().any(|&v| !v.is_finite()) || coeffs[1] == 0.0 {
        return Err("Invalid values for YCbCrCoefficients tag".to_string());
    }
    let ref_bw = read_f32_array(pipe, tags::TIFFTAG_REFERENCEBLACKWHITE, DEFAULT_REF_BLACK_WHITE);
    if ref_bw.iter().any(|&v| !(v > RBW_MIN && v < RBW_MAX)) {
        return Err("Invalid values for ReferenceBlackWhite tag".to_string());
    }
    Ok((coeffs, ref_bw))
}

fn parse_lab_ref_white(pipe: &TiffPipeline) -> Result<[f32; 3], String> {
    if let Some(val) = pipe.get_field(tags::TIFFTAG_WHITEPOINT) {
        let Some(v) = tag_value_to_f32_array::<2>(&val) else {
            return Err("Invalid value for WhitePoint tag.".to_string());
        };
        if !v[0].is_finite() || !v[1].is_finite() || v[1] <= 0.0 {
            return Err("Invalid value for WhitePoint tag.".to_string());
        }
        return Ok([
            (v[0] / v[1]) * 100.0_f32,
            100.0_f32,
            ((1.0_f32 - v[0] - v[1]) / v[1]) * 100.0_f32,
        ]);
    }
    // Match LibTIFF tif_aux.c default D50 chromaticity computed in f32.
    let sum = D50_X0 + D50_Y0 + D50_Z0;
    let wp_x = D50_X0 / sum;
    let wp_y = D50_Y0 / sum;
    Ok([
        (wp_x / wp_y) * 100.0_f32,
        100.0_f32,
        ((1.0_f32 - wp_x - wp_y) / wp_y) * 100.0_f32,
    ])
}

fn validate_colormap_present(pipe: &TiffPipeline, bps: u16) -> Result<(), String> {
    let expected = 1usize << bps;
    let has_cmap = pipe
        .get_field(tags::TIFFTAG_COLORMAP)
        .as_deref()
        .and_then(|val| val.as_u16_slice())
        .is_some_and(|s| s.len() >= expected * 3);
    if !has_cmap {
        return Err("Missing required \"Colormap\" tag".to_string());
    }
    Ok(())
}

fn alloc_3_tracked<T: Clone>(
    pipe: &mut TiffPipeline,
    len: usize,
    init: T,
    module: &'static str,
) -> TiffResult<([Vec<T>; 3], usize)> {
    let tracker = pipe.tracker_mut();
    let mut tracked = 0usize;
    let res: TiffResult<[Vec<T>; 3]> = (|| {
        let (r, br) = try_alloc_tracked_vec(tracker, len, init.clone(), module)?;
        tracked += br;
        let (g, bg) = try_alloc_tracked_vec(tracker, len, init.clone(), module)?;
        tracked += bg;
        let (b, bb) = try_alloc_tracked_vec(tracker, len, init, module)?;
        tracked += bb;
        Ok([r, g, b])
    })();
    match res {
        Ok(arr) => Ok((arr, tracked)),
        Err(e) => {
            tracker.record_free(tracked);
            Err(e)
        }
    }
}

fn configure_colormap(pipe: &mut TiffPipeline, bps: u16, luts: &mut RgbaLuts) -> TiffResult<usize> {
    const MOD: &str = "TIFFRGBAImageBegin";
    let expected = 1usize << bps;
    if bps <= 8 {
        let (mut channels, mut tracked) = alloc_3_tracked(pipe, expected, 0u8, MOD)?;
        let pal_len = 256 * (8usize / (bps as usize));
        let pal_map = match try_alloc_tracked_vec(pipe.tracker_mut(), pal_len, 0u32, MOD) {
            Ok((pv, bp)) => {
                tracked += bp;
                pv
            }
            Err(e) => {
                pipe.tracker_mut().record_free(tracked);
                return Err(e);
            }
        };
        let mut pal_map = pal_map;
        let assumed_8bit = {
            let cmap_val = pipe.get_field(tags::TIFFTAG_COLORMAP);
            let slice = cmap_val
                .as_deref()
                .and_then(|val| val.as_u16_slice())
                .filter(|s| s.len() >= expected * 3)
                .expect("ColorMap prevalidated");
            let [r8, g8, b8] = &mut channels;
            crate::types::fill_palette_maps(
                bps,
                [
                    &slice[0..expected],
                    &slice[expected..expected * 2],
                    &slice[expected * 2..expected * 3],
                ],
                [r8.as_mut_slice(), g8.as_mut_slice(), b8.as_mut_slice()],
                Some(&mut pal_map),
            )
        };
        emit_8bit_cmap_warning(pipe, assumed_8bit);
        let [r8, g8, b8] = channels;
        luts.red_cmap = Some(r8);
        luts.green_cmap = Some(g8);
        luts.blue_cmap = Some(b8);
        luts.pal_map = Some(pal_map);
        return Ok(tracked);
    }

    let (mut channels, tracked) = alloc_3_tracked(pipe, expected, 0u16, MOD)?;
    let assumed_8bit = {
        let cmap_val = pipe.get_field(tags::TIFFTAG_COLORMAP);
        let slice = cmap_val
            .as_deref()
            .and_then(|val| val.as_u16_slice())
            .filter(|s| s.len() >= expected * 3)
            .expect("ColorMap prevalidated");
        let r_s = &slice[0..expected];
        let g_s = &slice[expected..expected * 2];
        let b_s = &slice[expected * 2..expected * 3];
        let is_8bit = !r_s.iter().chain(g_s).chain(b_s).any(|&v| v >= 256);
        if is_8bit {
            for i in 0..expected {
                channels[0][i] = r_s[i] << 8;
                channels[1][i] = g_s[i] << 8;
                channels[2][i] = b_s[i] << 8;
            }
        } else {
            channels[0].copy_from_slice(r_s);
            channels[1].copy_from_slice(g_s);
            channels[2].copy_from_slice(b_s);
        }
        is_8bit
    };
    emit_8bit_cmap_warning(pipe, assumed_8bit);
    luts.cmap16 = Some(channels);
    Ok(tracked)
}

fn emit_8bit_cmap_warning(pipe: &TiffPipeline, assumed_8bit: bool) {
    if assumed_8bit {
        pipe.doc().diagnostic_handler().emit(&Diagnostic::warning(
            "TIFFRGBAImageBegin",
            "Assuming 8-bit colormap",
            vec![],
        ));
    }
}

fn compute_alpha(t: &ParsedTags) -> AlphaKind {
    if t.extra_count >= 1 {
        match t.first_extra_sample.unwrap_or(tags::EXTRASAMPLE_UNSPECIFIED) {
            tags::EXTRASAMPLE_UNSPECIFIED => {
                if t.samplesperpixel > 3 {
                    AlphaKind::Associated
                } else {
                    AlphaKind::None
                }
            }
            tags::EXTRASAMPLE_ASSOCALPHA => AlphaKind::Associated,
            tags::EXTRASAMPLE_UNASSALPHA => AlphaKind::Unassociated,
            _ => AlphaKind::None,
        }
    } else if t.photometric == tags::PHOTOMETRIC_RGB && t.samplesperpixel == 4 {
        AlphaKind::Associated
    } else {
        AlphaKind::None
    }
}

/// Validates and initializes [`SetupResult`] matching `TIFFRGBAImageBegin`.
pub(crate) fn setup_rgba_image(
    pipe: &mut TiffPipeline,
    stop_on_error: bool,
    mode: RgbaDecodeMode,
) -> TiffResult<SetupResult> {
    const MOD: &str = "TIFFRGBAImageBegin";

    let mut t = parse_tags(pipe, true).map_err(TiffError::Unsupported)?;
    validate_common_tags(pipe, &t, mode).map_err(TiffError::Unsupported)?;

    let is_contig = t.planarconfig == tags::PLANARCONFIG_CONTIG || t.samplesperpixel == 1;
    let sgilog = is_sgilog_log(t.compression, t.photometric);
    let can_try_jpeg_rgb = t.photometric == tags::PHOTOMETRIC_YCBCR
        && t.compression == tags::COMPRESSION_JPEG
        && t.planarconfig == tags::PLANARCONFIG_CONTIG
        && t.samplesperpixel == 3;
    let pre_effective_bps = if sgilog { 8 } else { t.bitspersample };

    // Perform pure pre-mutation checks BEFORE mutating `pipe`.
    if !can_try_jpeg_rgb {
        validate_begin_constraints(&t, t.photometric, pre_effective_bps, is_contig, mode)
            .map_err(TiffError::Unsupported)?;
    } else {
        validate_begin_constraints(&t, tags::PHOTOMETRIC_RGB, pre_effective_bps, is_contig, mode)
            .map_err(TiffError::Unsupported)?;
    }

    if t.photometric == tags::PHOTOMETRIC_PALETTE {
        validate_colormap_present(pipe, pre_effective_bps).map_err(TiffError::Unsupported)?;
    }
    let pre_lab_white = if matches!(
        t.photometric,
        tags::PHOTOMETRIC_CIELAB | tags::PHOTOMETRIC_ICCLAB | tags::PHOTOMETRIC_ITULAB
    ) {
        Some(parse_lab_ref_white(pipe).map_err(TiffError::Unsupported)?)
    } else {
        None
    };
    let pre_ycbcr_params = if t.photometric == tags::PHOTOMETRIC_YCBCR && !can_try_jpeg_rgb {
        Some(validate_ycbcr_params(pipe).map_err(TiffError::Unsupported)?)
    } else {
        None
    };

    if let Some(orient_raw) = t.unknown_orient_raw {
        pipe.doc().diagnostic_handler().emit(&Diagnostic::warning(
            MOD,
            "Unknown orientation {}, defaulting to TOPLEFT",
            vec![DiagArg::Str(orient_raw.to_string())],
        ));
    }

    let mut restore = PipeRestoreState::capture(pipe);
    let mut tracked_lut_bytes = 0usize;

    let setup_res: TiffResult<(u16, u16, RgbaLuts)> = (|| {
        if sgilog {
            pipe.set_field(
                tags::TIFFTAG_SGILOGDATAFMT,
                TagValue::SLong(vec![tags::SGILOGDATAFMT_8BIT]),
            )?;
            restore.mutated_sgilog = true;
            t.bitspersample = read_u16_field_defaulted(pipe, tags::TIFFTAG_BITSPERSAMPLE, 8);
            if t.bitspersample != 8 {
                return Err(TiffError::Unsupported(format!(
                    "SGILOGDATAFMT_8BIT did not select 8-bit samples (got {})",
                    t.bitspersample
                )));
            }
            t.sampleformat =
                read_u16_field_defaulted(pipe, tags::TIFFTAG_SAMPLEFORMAT, tags::SAMPLEFORMAT_UINT);
        }

        let mut effective_photometric = t.photometric;
        let mut ycbcr_params = pre_ycbcr_params;
        if can_try_jpeg_rgb {
            if pipe
                .set_field(
                    tags::TIFFTAG_JPEGCOLORMODE,
                    TagValue::SLong(vec![tags::JPEGCOLORMODE_RGB]),
                )
                .is_ok()
            {
                restore.mutated_jpeg = true;
                effective_photometric = tags::PHOTOMETRIC_RGB;
            } else {
                validate_begin_constraints(
                    &t,
                    tags::PHOTOMETRIC_YCBCR,
                    t.bitspersample,
                    is_contig,
                    mode,
                )
                .map_err(TiffError::Unsupported)?;
                ycbcr_params = Some(validate_ycbcr_params(pipe).map_err(TiffError::Unsupported)?);
            }
        }

        let libtiff_photometric = match effective_photometric {
            tags::PHOTOMETRIC_LOGL => tags::PHOTOMETRIC_MINISBLACK,
            tags::PHOTOMETRIC_LOGLUV => tags::PHOTOMETRIC_RGB,
            other => other,
        };

        let alpha = compute_alpha(&t);
        let mut luts = RgbaLuts::default();

        if alpha == AlphaKind::Unassociated {
            luts.ua_to_aa = Some(Cow::Borrowed(cached_ua_to_aa()));
        }
        if t.bitspersample == 16 {
            luts.bitdepth_16_to_8 = Some(Cow::Borrowed(cached_bitdepth_16_to_8()));
        }

        match effective_photometric {
            tags::PHOTOMETRIC_MINISWHITE | tags::PHOTOMETRIC_MINISBLACK | tags::PHOTOMETRIC_LOGL => {
                if t.bitspersample <= 16 {
                    let (map, bw_map, bytes) = try_build_bw_maps(
                        t.bitspersample,
                        libtiff_photometric,
                        pipe.tracker_mut(),
                    )?;
                    tracked_lut_bytes += bytes;
                    luts.map = Some(map);
                    luts.bw_map = Some(bw_map);
                }
            }
            tags::PHOTOMETRIC_PALETTE => {
                tracked_lut_bytes += configure_colormap(pipe, t.bitspersample, &mut luts)?;
            }
            tags::PHOTOMETRIC_YCBCR => {
                let (coeffs, ref_bw) = ycbcr_params.expect("validated YCbCr params");
                let bytes = size_of::<YCbCrToRgb>();
                let bytes_isize =
                    isize::try_from(bytes).map_err(|_| TiffError::integer_overflow(MOD))?;
                pipe.tracker_mut().record_alloc(bytes_isize, MOD)?;
                tracked_lut_bytes += bytes;
                luts.ycbcr_to_rgb = Some(Box::new(YCbCrToRgb::init_lenient(&coeffs, &ref_bw)));
            }
            tags::PHOTOMETRIC_CIELAB | tags::PHOTOMETRIC_ICCLAB | tags::PHOTOMETRIC_ITULAB => {
                let ref_white = pre_lab_white.expect("validated Lab ref white");
                let bytes = size_of::<CieLabToRgb>();
                let bytes_isize =
                    isize::try_from(bytes).map_err(|_| TiffError::integer_overflow(MOD))?;
                pipe.tracker_mut().record_alloc(bytes_isize, MOD)?;
                tracked_lut_bytes += bytes;
                luts.cielab_to_rgb =
                    Some(Box::new(CieLabToRgb::init_lenient(&TiffDisplay::srgb(), &ref_white)));
            }
            _ => {}
        }

        Ok((effective_photometric, libtiff_photometric, luts))
    })();

    let (effective_photometric, libtiff_photometric, luts) = match setup_res {
        Ok(v) => v,
        Err(e) => {
            pipe.tracker_mut().record_free(tracked_lut_bytes);
            restore.restore(pipe);
            return Err(e);
        }
    };

    let alpha = compute_alpha(&t);
    let meta = RgbaImageMeta {
        width: t.width,
        height: t.height,
        bitspersample: t.bitspersample,
        samplesperpixel: t.samplesperpixel,
        sampleformat: t.sampleformat,
        photometric: libtiff_photometric,
        effective_photometric,
        source_photometric: t.photometric,
        compression: t.compression,
        planarconfig: t.planarconfig,
        orientation: t.orientation,
        req_orientation: Orientation::BotLeft,
        alpha,
        is_contig,
        stop_on_error,
        mode,
        row_offset: 0,
        col_offset: 0,
        ycbcr_subsampling: t.ycbcr_subsampling,
        dot_range: t.dot_range,
    };

    Ok(SetupResult {
        meta,
        luts,
        rows_per_strip: t.rows_per_strip,
        tile_width: t.tile_width,
        tile_length: t.tile_length,
        is_tiled: t.is_tiled,
        fill_order: t.fill_order,
        tracked_lut_bytes,
        restore,
    })
}
