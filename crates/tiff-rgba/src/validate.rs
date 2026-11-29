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

use tiff_codecs::TiffPipeline;
use tiff_core::color::{CieLabToRgb, TiffDisplay, YCbCrToRgb, D50_X0, D50_Y0, D50_Z0};
use tiff_core::error::{DiagArg, Diagnostic};
use tiff_core::tags;
use tiff_io::{CodecFactory, TagValue};

use crate::types::{
    build_bitdepth_16_to_8_lut, build_bw_maps, build_palette_maps, build_ua_to_aa_lut, AlphaKind,
    Orientation, RgbaDecodeMode, RgbaImageMeta, RgbaLuts,
};

const DEFAULT_YCBCR_COEFFS: [f32; 3] = [0.299, 0.587, 0.114];
const DEFAULT_REF_BLACK_WHITE: [f32; 6] = [0.0, 255.0, 128.0, 255.0, 128.0, 255.0];

/// Internal configured state returned by [`setup_rgba_image`].
pub(crate) struct SetupResult {
    pub meta: RgbaImageMeta,
    pub luts: RgbaLuts,
    pub effective_photometric: u16,
    pub missing_colormap: bool,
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
    ink_set: u16,
    ycbcr_subsampling: [u16; 2],
    dot_range: [u16; 2],
    orientation: Orientation,
    first_extra_sample: Option<u16>,
    extra_count: usize,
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

pub(crate) fn tag_value_to_f32_vec(val: &TagValue) -> Option<Vec<f32>> {
    match val {
        TagValue::Float(v) => Some(v.clone()),
        TagValue::Double(v) => Some(v.iter().map(|&x| x as f32).collect()),
        TagValue::Rational(v) => Some(
            v.iter()
                .map(|&(num, den)| {
                    if den == 0 {
                        0.0
                    } else {
                        (num as f64 / den as f64) as f32
                    }
                })
                .collect(),
        ),
        TagValue::Short(v) => Some(v.iter().map(|&x| x as f32).collect()),
        TagValue::Long(v) => Some(v.iter().map(|&x| x as f32).collect()),
        TagValue::SLong(v) => Some(v.iter().map(|&x| x as f32).collect()),
        _ => None,
    }
}

fn read_f32_array<const N: usize>(pipe: &TiffPipeline, tag: u32, fallback: [f32; N]) -> [f32; N] {
    pipe.get_field_defaulted(tag)
        .and_then(|val| tag_value_to_f32_vec(&val))
        .filter(|vec| vec.len() >= N)
        .map_or(fallback, |vec| {
            let mut out = fallback;
            out.copy_from_slice(&vec[..N]);
            out
        })
}

fn parse_tags(pipe: &TiffPipeline) -> Result<ParsedTags, String> {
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
    let photometric = pipe
        .get_field(tags::TIFFTAG_PHOTOMETRIC)
        .and_then(|v| v.as_u16())
        .ok_or_else(|| {
            "Sorry, can not handle images without PhotometricInterpretation tag".to_string()
        })?;
    let planarconfig =
        read_u16_field_defaulted(pipe, tags::TIFFTAG_PLANARCONFIG, tags::PLANARCONFIG_CONTIG);
    let ink_set = read_u16_field_defaulted(pipe, tags::TIFFTAG_INKSET, tags::INKSET_CMYK);
    let ycbcr_subsampling =
        read_u16_pair_defaulted(pipe, tags::TIFFTAG_YCBCRSUBSAMPLING, [2, 2]);
    let dot_max = if bitspersample >= 16 { 65535 } else { 255 };
    let dot_range = read_u16_pair_defaulted(pipe, tags::TIFFTAG_DOTRANGE, [0, dot_max]);

    let orient_raw =
        read_u16_field_defaulted(pipe, tags::TIFFTAG_ORIENTATION, tags::ORIENTATION_TOPLEFT);
    let orientation = Orientation::from_u16(orient_raw).unwrap_or_else(|| {
        pipe.doc().diagnostic_handler().emit(&Diagnostic::warning(
            "TIFFRGBAImageBegin",
            "Unknown orientation {}, defaulting to TOPLEFT",
            vec![DiagArg::Str(orient_raw.to_string())],
        ));
        Orientation::TopLeft
    });

    let extra_val = pipe.get_field_defaulted(tags::TIFFTAG_EXTRASAMPLES);
    let extra_slice = extra_val
        .as_deref()
        .and_then(|v| v.as_u16_slice())
        .unwrap_or(&[]);
    let (extra_count, first_extra_sample) = (extra_slice.len(), extra_slice.first().copied());

    Ok(ParsedTags {
        width,
        height,
        compression,
        bitspersample,
        sampleformat,
        samplesperpixel,
        photometric,
        planarconfig,
        ink_set,
        ycbcr_subsampling,
        dot_range,
        orientation,
        first_extra_sample,
        extra_count,
    })
}

fn validate_chunk_geometry(pipe: &TiffPipeline) -> Result<(), String> {
    if pipe.doc().is_tiled() {
        let tw = read_u32_field(pipe, tags::TIFFTAG_TILEWIDTH).unwrap_or(0);
        let tl = read_u32_field(pipe, tags::TIFFTAG_TILELENGTH).unwrap_or(0);
        if tw == 0 || tl == 0 {
            return Err("Invalid tile dimensions: TileWidth and TileLength must be non-zero".to_string());
        }
    } else {
        let rps = pipe
            .get_field_defaulted(tags::TIFFTAG_ROWSPERSTRIP)
            .and_then(|v| v.as_u32())
            .unwrap_or(0);
        if rps == 0 {
            return Err("Invalid strip geometry: RowsPerStrip must be non-zero".to_string());
        }
    }
    Ok(())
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

    validate_chunk_geometry(pipe)?;

    if !is_sgilog_log(t.compression, t.photometric) {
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

    let color_channels = t.samplesperpixel.saturating_sub(t.extra_count as u16);

    match t.photometric {
        tags::PHOTOMETRIC_MINISWHITE | tags::PHOTOMETRIC_MINISBLACK => {
            if t.planarconfig == tags::PLANARCONFIG_CONTIG
                && t.samplesperpixel != 1
                && t.bitspersample < 8
            {
                return Err(format!(
                    "Sorry, can not handle image with PhotometricInterpretation={}, SamplesPerPixel={} and BitsPerSample={}",
                    t.photometric, t.samplesperpixel, t.bitspersample
                ));
            }
        }
        tags::PHOTOMETRIC_YCBCR => {
            if t.planarconfig == tags::PLANARCONFIG_CONTIG && t.samplesperpixel != 3 {
                return Err(format!(
                    "Sorry, can not handle YCbCr image with SamplesPerPixel={}",
                    t.samplesperpixel
                ));
            }
            if !is_supported_ycbcr_subsampling(t.ycbcr_subsampling) {
                return Err(format!(
                    "Sorry, can not handle YCbCr image with subsampling ({},{})",
                    t.ycbcr_subsampling[0], t.ycbcr_subsampling[1]
                ));
            }
            if t.width < t.ycbcr_subsampling[0] as u32 || t.height < t.ycbcr_subsampling[1] as u32 {
                return Err(format!(
                    "YCbCr subsampling ({},{}) incompatible with image size {}x{}",
                    t.ycbcr_subsampling[0], t.ycbcr_subsampling[1], t.width, t.height
                ));
            }
        }
        tags::PHOTOMETRIC_RGB => {
            if color_channels < 3 {
                return Err(format!(
                    "Sorry, can not handle RGB image with ColorChannels={color_channels}"
                ));
            }
        }
        tags::PHOTOMETRIC_PALETTE => {
            if t.planarconfig == tags::PLANARCONFIG_CONTIG
                && t.samplesperpixel != 1
                && t.bitspersample < 8
            {
                return Err(format!(
                    "Sorry, can not handle image with PhotometricInterpretation=3, SamplesPerPixel={} and BitsPerSample={}",
                    t.samplesperpixel, t.bitspersample
                ));
            }
            if t.bitspersample > 16 || (t.bitspersample == 32) {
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
        }
        tags::PHOTOMETRIC_LOGL => {
            if t.compression != tags::COMPRESSION_SGILOG {
                return Err(format!(
                    "Sorry, LogL data must have Compression={}",
                    tags::COMPRESSION_SGILOG
                ));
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
        }
        tags::PHOTOMETRIC_CIELAB => {
            if color_channels != 3 || t.samplesperpixel != 3 {
                return Err(format!(
                    "Sorry, can not handle CIE L*a*b* image with SamplesPerPixel={}",
                    t.samplesperpixel
                ));
            }
        }
        tags::PHOTOMETRIC_ICCLAB | tags::PHOTOMETRIC_ITULAB if mode == RgbaDecodeMode::Extended => {
            if color_channels != 3 || t.samplesperpixel != 3 {
                return Err(format!(
                    "Sorry, can not handle Lab image with SamplesPerPixel={}",
                    t.samplesperpixel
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
    let parsed = parse_tags(pipe)?;
    validate_common_tags(pipe, &parsed, mode)
}

fn build_cielab_converter(pipe: &TiffPipeline) -> Box<CieLabToRgb> {
    let ref_white = pipe
        .get_field(tags::TIFFTAG_WHITEPOINT)
        .and_then(|val| tag_value_to_f32_vec(&val))
        .filter(|v| v.len() >= 2 && v[1] != 0.0)
        .map_or([D50_X0, D50_Y0, D50_Z0], |v| {
            let (x, y) = (v[0], v[1]);
            [(x / y) * 100.0, 100.0, ((1.0 - x - y) / y) * 100.0]
        });
    let display = TiffDisplay::srgb();
    Box::new(CieLabToRgb::init_lenient(&display, &ref_white))
}

fn configure_colormap(
    pipe: &TiffPipeline,
    bps: u16,
    luts: &mut RgbaLuts,
) -> bool {
    let expected = 1usize << bps;
    if let Some(slice) = pipe
        .get_field(tags::TIFFTAG_COLORMAP)
        .and_then(|val| val.as_u16_slice().map(|s| s.to_vec()))
        .filter(|s| s.len() >= expected * 3)
    {
        let r = &slice[0..expected];
        let g = &slice[expected..expected * 2];
        let b = &slice[expected * 2..expected * 3];
        if bps <= 8 {
            let (r8, g8, b8, pal_map) = build_palette_maps(bps, r, g, b);
            luts.red_cmap = Some(r8);
            luts.green_cmap = Some(g8);
            luts.blue_cmap = Some(b8);
            luts.pal_map = pal_map;
        } else {
            luts.cmap16 = Some([r.to_vec(), g.to_vec(), b.to_vec()]);
        }
        return false;
    }

    pipe.doc().diagnostic_handler().emit(&Diagnostic::warning(
        "TIFFRGBAImageBegin",
        "Missing needed \"Colormap\" tag",
        vec![],
    ));
    let max_idx = (expected - 1).max(1);
    let ramp16: Vec<u16> = (0..expected)
        .map(|i| ((i * 65535) / max_idx) as u16)
        .collect();
    if bps <= 8 {
        let (r8, g8, b8, pal_map) = build_palette_maps(bps, &ramp16, &ramp16, &ramp16);
        luts.red_cmap = Some(r8);
        luts.green_cmap = Some(g8);
        luts.blue_cmap = Some(b8);
        luts.pal_map = pal_map;
    } else {
        luts.cmap16 = Some([ramp16.clone(), ramp16.clone(), ramp16]);
    }
    true
}

fn compute_alpha(t: &ParsedTags) -> AlphaKind {
    if t.photometric == tags::PHOTOMETRIC_RGB {
        if t.extra_count == 0 {
            if t.samplesperpixel >= 4 {
                AlphaKind::Associated
            } else {
                AlphaKind::None
            }
        } else {
            match t.first_extra_sample.unwrap_or(tags::EXTRASAMPLE_UNSPECIFIED) {
                tags::EXTRASAMPLE_UNASSALPHA => AlphaKind::Unassociated,
                _ => AlphaKind::Associated,
            }
        }
    } else if t.extra_count > 0 {
        AlphaKind::from_extra_sample(t.first_extra_sample.unwrap_or(tags::EXTRASAMPLE_UNSPECIFIED))
    } else {
        AlphaKind::None
    }
}

/// Validates and initializes [`SetupResult`] matching `TIFFRGBAImageBegin`.
pub(crate) fn setup_rgba_image(
    pipe: &mut TiffPipeline,
    stop_on_error: bool,
    mode: RgbaDecodeMode,
) -> Result<SetupResult, String> {
    let mut t = parse_tags(pipe)?;
    validate_common_tags(pipe, &t, mode)?;

    // Configure SGILog / PixarLog to deliver 8-bit decoded samples cleanly.
    if is_sgilog_log(t.compression, t.photometric) {
        pipe.set_field(
            tags::TIFFTAG_SGILOGDATAFMT,
            TagValue::SLong(vec![tags::SGILOGDATAFMT_8BIT]),
        )
        .map_err(|e| format!("Failed to set SGILOGDATAFMT_8BIT: {e}"))?;
        t.bitspersample = read_u16_field_defaulted(pipe, tags::TIFFTAG_BITSPERSAMPLE, 8);
        t.sampleformat =
            read_u16_field_defaulted(pipe, tags::TIFFTAG_SAMPLEFORMAT, tags::SAMPLEFORMAT_UINT);
    } else if t.compression == tags::COMPRESSION_PIXARLOG {
        pipe.set_field(
            tags::TIFFTAG_PIXARLOGDATAFMT,
            TagValue::SLong(vec![tags::PIXARLOGDATAFMT_8BIT]),
        )
        .map_err(|e| format!("Failed to set PIXARLOGDATAFMT_8BIT: {e}"))?;
        t.bitspersample = read_u16_field_defaulted(pipe, tags::TIFFTAG_BITSPERSAMPLE, 8);
        t.sampleformat =
            read_u16_field_defaulted(pipe, tags::TIFFTAG_SAMPLEFORMAT, tags::SAMPLEFORMAT_UINT);
    }

    let mut effective_photometric = t.photometric;
    if t.photometric == tags::PHOTOMETRIC_YCBCR
        && t.compression == tags::COMPRESSION_JPEG
        && t.planarconfig == tags::PLANARCONFIG_CONTIG
        && t.samplesperpixel == 3
        && pipe
            .set_field(
                tags::TIFFTAG_JPEGCOLORMODE,
                TagValue::SLong(vec![tags::JPEGCOLORMODE_RGB]),
            )
            .is_ok()
    {
        effective_photometric = tags::PHOTOMETRIC_RGB;
    }

    // Begin-phase format constraints matching LibTIFF 4.7.2 pick-case checks.
    if mode == RgbaDecodeMode::LibTiff {
        match effective_photometric {
            tags::PHOTOMETRIC_RGB if t.bitspersample < 8 => {
                return Err(format!(
                    "Sorry, can not handle RGB image with {}-bit samples",
                    t.bitspersample
                ));
            }
            tags::PHOTOMETRIC_PALETTE => {
                if t.planarconfig == tags::PLANARCONFIG_SEPARATE {
                    return Err("Sorry, can not handle Palette image with separate planes".to_string());
                }
                if t.bitspersample == 16 {
                    return Err("Sorry, can not handle 16-bit Palette image".to_string());
                }
            }
            tags::PHOTOMETRIC_SEPARATED => {
                if t.bitspersample != 8 {
                    return Err(format!(
                        "Sorry, can not handle separated image with {}-bit samples",
                        t.bitspersample
                    ));
                }
                if t.planarconfig == tags::PLANARCONFIG_SEPARATE && t.samplesperpixel > 4 {
                    return Err(format!(
                        "Sorry, can not handle separate separated image with SamplesPerPixel={}",
                        t.samplesperpixel
                    ));
                }
            }
            tags::PHOTOMETRIC_YCBCR => {
                if t.bitspersample != 8 {
                    return Err(format!(
                        "Sorry, can not handle YCbCr image with {}-bit samples",
                        t.bitspersample
                    ));
                }
                if t.planarconfig == tags::PLANARCONFIG_SEPARATE && t.ycbcr_subsampling != [1, 1] {
                    return Err(
                        "Sorry, can not handle YCbCr image with separate planes and subsampling"
                            .to_string(),
                    );
                }
            }
            tags::PHOTOMETRIC_CIELAB if t.planarconfig == tags::PLANARCONFIG_SEPARATE => {
                return Err(
                    "Sorry, can not handle CIE L*a*b* image with separate planes".to_string()
                );
            }
            _ => {}
        }
    }

    let is_contig = t.planarconfig == tags::PLANARCONFIG_CONTIG || t.samplesperpixel == 1;
    let alpha = compute_alpha(&t);

    let mut luts = RgbaLuts::default();
    let mut missing_colormap = false;

    if alpha == AlphaKind::Unassociated {
        luts.ua_to_aa = Some(build_ua_to_aa_lut());
    }
    if t.bitspersample == 16 {
        luts.bitdepth_16_to_8 = Some(build_bitdepth_16_to_8_lut());
    }

    match effective_photometric {
        tags::PHOTOMETRIC_MINISWHITE | tags::PHOTOMETRIC_MINISBLACK | tags::PHOTOMETRIC_LOGL => {
            if t.bitspersample <= 8 {
                let (map, bw_map) = build_bw_maps(t.bitspersample, effective_photometric);
                luts.map = Some(map);
                luts.bw_map = bw_map;
            }
        }
        tags::PHOTOMETRIC_PALETTE => {
            missing_colormap = configure_colormap(pipe, t.bitspersample, &mut luts);
        }
        tags::PHOTOMETRIC_YCBCR => {
            let coeffs = read_f32_array(pipe, tags::TIFFTAG_YCBCRCOEFFICIENTS, DEFAULT_YCBCR_COEFFS);
            let ref_bw =
                read_f32_array(pipe, tags::TIFFTAG_REFERENCEBLACKWHITE, DEFAULT_REF_BLACK_WHITE);
            luts.ycbcr_to_rgb = Some(Box::new(YCbCrToRgb::init_lenient(&coeffs, &ref_bw)));
        }
        tags::PHOTOMETRIC_CIELAB | tags::PHOTOMETRIC_ICCLAB | tags::PHOTOMETRIC_ITULAB => {
            luts.cielab_to_rgb = Some(build_cielab_converter(pipe));
        }
        _ => {}
    }

    let meta = RgbaImageMeta {
        width: t.width,
        height: t.height,
        bitspersample: t.bitspersample,
        samplesperpixel: t.samplesperpixel,
        sampleformat: t.sampleformat,
        photometric: t.photometric,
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
        effective_photometric,
        missing_colormap,
    })
}
