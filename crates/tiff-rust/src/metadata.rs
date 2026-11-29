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

//! Directory metadata snapshot ([`DirectoryInfo`]) and GeoTIFF/GDAL tag helpers ([`GeoTiffTags`]).

use tiff_codecs::TiffPipeline;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags;
use tiff_io::field::{
    TIFFTAG_GEO_ASCII_PARAMS, TIFFTAG_GEO_DOUBLE_PARAMS, TIFFTAG_GEO_KEY_DIRECTORY,
    TIFFTAG_GEO_PIXEL_SCALE,
};
use tiff_io::header::Endian;
use tiff_io::tag_value::TagValue;
use tiff_rgba::Orientation;

use crate::types::{
    checked_usize, Compression, Photometric, PlanarConfig, Predictor, SampleFormat, TiffFormat,
};

#[cfg(test)]
#[path = "metadata_tests.rs"]
mod metadata_tests;

pub(crate) fn first_u16_defaulted(pipe: &TiffPipeline, tag: u32, fallback: u16) -> u16 {
    pipe.get_field_defaulted(tag)
        .and_then(|v| {
            v.as_u16()
                .or_else(|| v.as_u16_slice().and_then(|s| s.first().copied()))
        })
        .unwrap_or(fallback)
}

pub(crate) fn extract_subifd_offsets(pipe: &TiffPipeline) -> Vec<u64> {
    let Some(val) = pipe.get_field(tags::TIFFTAG_SUBIFD) else {
        return Vec::new();
    };
    if let Some(s) = val.as_u64_slice() {
        s.to_vec()
    } else if let Some(s) = val.as_u32_slice() {
        s.iter().map(|&v| u64::from(v)).collect()
    } else {
        Vec::new()
    }
}

fn read_f64_vec(pipe: &TiffPipeline, tag: u32) -> Option<Vec<f64>> {
    let val = pipe.get_field(tag)?;
    match val.as_ref() {
        TagValue::Double(v) => Some(v.clone()),
        TagValue::Float(v) => Some(v.iter().map(|&x| f64::from(x)).collect()),
        _ => None,
    }
}

/// Extracted or builder-constructed GeoTIFF (`33550..34737`) and GDAL (`42112..42113`) tags.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GeoTiffTags {
    pixel_scale: Option<Vec<f64>>,
    tiepoints: Option<Vec<f64>>,
    transformation: Option<Vec<f64>>,
    geo_key_directory: Option<Vec<u16>>,
    geo_double_params: Option<Vec<f64>>,
    geo_ascii_params: Option<String>,
    gdal_metadata: Option<String>,
    gdal_nodata: Option<String>,
}

impl GeoTiffTags {
    /// Creates an empty [`GeoTiffTags`] container.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Extracts all present GeoTIFF and GDAL tags from the active directory of `pipe`.
    #[must_use]
    pub fn from_pipeline(pipe: &TiffPipeline) -> Self {
        Self {
            pixel_scale: read_f64_vec(pipe, TIFFTAG_GEO_PIXEL_SCALE),
            tiepoints: read_f64_vec(pipe, tags::TIFFTAG_MODELTIEPOINTTAG),
            transformation: read_f64_vec(pipe, tags::TIFFTAG_MODELTRANSFORMATIONTAG),
            geo_key_directory: pipe
                .get_field(TIFFTAG_GEO_KEY_DIRECTORY)
                .and_then(|v| v.as_u16_slice().map(|s| s.to_vec())),
            geo_double_params: read_f64_vec(pipe, TIFFTAG_GEO_DOUBLE_PARAMS),
            geo_ascii_params: pipe
                .get_field(TIFFTAG_GEO_ASCII_PARAMS)
                .and_then(|v| v.as_str().map(ToOwned::to_owned)),
            gdal_metadata: pipe
                .get_field(tags::TIFFTAG_GDAL_METADATA)
                .and_then(|v| v.as_str().map(ToOwned::to_owned)),
            gdal_nodata: pipe
                .get_field(tags::TIFFTAG_GDAL_NODATA)
                .and_then(|v| v.as_str().map(ToOwned::to_owned)),
        }
    }

    /// Writes all populated GeoTIFF and GDAL tags onto the active directory of `pipe`.
    pub(crate) fn apply_to_pipeline(&self, pipe: &mut TiffPipeline) -> TiffResult<()> {
        let entries: [(u32, Option<TagValue>); 8] = [
            (
                TIFFTAG_GEO_PIXEL_SCALE,
                self.pixel_scale
                    .as_ref()
                    .map(|v| TagValue::Double(v.clone())),
            ),
            (
                tags::TIFFTAG_MODELTIEPOINTTAG,
                self.tiepoints.as_ref().map(|v| TagValue::Double(v.clone())),
            ),
            (
                tags::TIFFTAG_MODELTRANSFORMATIONTAG,
                self.transformation
                    .as_ref()
                    .map(|v| TagValue::Double(v.clone())),
            ),
            (
                TIFFTAG_GEO_KEY_DIRECTORY,
                self.geo_key_directory
                    .as_ref()
                    .map(|v| TagValue::Short(v.clone())),
            ),
            (
                TIFFTAG_GEO_DOUBLE_PARAMS,
                self.geo_double_params
                    .as_ref()
                    .map(|v| TagValue::Double(v.clone())),
            ),
            (
                TIFFTAG_GEO_ASCII_PARAMS,
                self.geo_ascii_params.as_deref().map(TagValue::from_str),
            ),
            (
                tags::TIFFTAG_GDAL_METADATA,
                self.gdal_metadata.as_deref().map(TagValue::from_str),
            ),
            (
                tags::TIFFTAG_GDAL_NODATA,
                self.gdal_nodata.as_deref().map(TagValue::from_str),
            ),
        ];
        for (tag, val) in entries {
            if let Some(tv) = val {
                pipe.set_field(tag, tv)?;
            }
        }
        Ok(())
    }

    /// Returns `true` if no GeoTIFF or GDAL tags are populated.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Returns `ModelPixelScaleTag` (tag 33550), typically `[sx, sy, sz]`.
    #[must_use]
    pub fn pixel_scale(&self) -> Option<&[f64]> {
        self.pixel_scale.as_deref()
    }

    /// Returns `ModelTiepointTag` (tag 33922), typically `6 * N` raster/model tiepoints.
    #[must_use]
    pub fn tiepoints(&self) -> Option<&[f64]> {
        self.tiepoints.as_deref()
    }

    /// Returns `ModelTransformationTag` (tag 34264), typically a 16-element 4x4 affine matrix.
    #[must_use]
    pub fn transformation(&self) -> Option<&[f64]> {
        self.transformation.as_deref()
    }

    /// Returns `GeoKeyDirectoryTag` (tag 34735) raw `u16` key array.
    #[must_use]
    pub fn geo_key_directory(&self) -> Option<&[u16]> {
        self.geo_key_directory.as_deref()
    }

    /// Returns `GeoDoubleParamsTag` (tag 34736).
    #[must_use]
    pub fn geo_double_params(&self) -> Option<&[f64]> {
        self.geo_double_params.as_deref()
    }

    /// Returns `GeoAsciiParamsTag` (tag 34737).
    #[must_use]
    pub fn geo_ascii_params(&self) -> Option<&str> {
        self.geo_ascii_params.as_deref()
    }

    /// Returns `GDAL_METADATA` XML string (tag 42112).
    #[must_use]
    pub fn gdal_metadata(&self) -> Option<&str> {
        self.gdal_metadata.as_deref()
    }

    /// Returns `GDAL_NODATA` ASCII string (tag 42113).
    #[must_use]
    pub fn gdal_nodata(&self) -> Option<&str> {
        self.gdal_nodata.as_deref()
    }

    /// Sets `ModelPixelScaleTag` (tag 33550).
    #[must_use]
    pub fn with_pixel_scale(mut self, scale: impl Into<Vec<f64>>) -> Self {
        self.pixel_scale = Some(scale.into());
        self
    }

    /// Sets `ModelTiepointTag` (tag 33922).
    #[must_use]
    pub fn with_tiepoints(mut self, tiepoints: impl Into<Vec<f64>>) -> Self {
        self.tiepoints = Some(tiepoints.into());
        self
    }

    /// Sets `ModelTransformationTag` (tag 34264).
    #[must_use]
    pub fn with_transformation(mut self, matrix: impl Into<Vec<f64>>) -> Self {
        self.transformation = Some(matrix.into());
        self
    }

    /// Sets `GeoKeyDirectoryTag` (tag 34735).
    #[must_use]
    pub fn with_geo_key_directory(mut self, keys: impl Into<Vec<u16>>) -> Self {
        self.geo_key_directory = Some(keys.into());
        self
    }

    /// Sets `GeoDoubleParamsTag` (tag 34736).
    #[must_use]
    pub fn with_geo_double_params(mut self, params: impl Into<Vec<f64>>) -> Self {
        self.geo_double_params = Some(params.into());
        self
    }

    /// Sets `GeoAsciiParamsTag` (tag 34737).
    #[must_use]
    pub fn with_geo_ascii_params(mut self, ascii: impl Into<String>) -> Self {
        self.geo_ascii_params = Some(ascii.into());
        self
    }

    /// Sets `GDAL_METADATA` (tag 42112).
    #[must_use]
    pub fn with_gdal_metadata(mut self, xml: impl Into<String>) -> Self {
        self.gdal_metadata = Some(xml.into());
        self
    }

    /// Sets `GDAL_NODATA` (tag 42113).
    #[must_use]
    pub fn with_gdal_nodata(mut self, nodata: impl Into<String>) -> Self {
        self.gdal_nodata = Some(nodata.into());
        self
    }
}

/// Snapshot of the active TIFF directory's geometry, coding, sub-IFD links, and GeoTIFF metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct DirectoryInfo {
    /// Zero-based directory index in the active chain (`u32::MAX` for custom directories).
    pub directory_index: u32,
    /// Byte offset of this IFD in the stream.
    pub offset: u64,
    /// Container format (`Classic` or `BigTiff`).
    pub format: TiffFormat,
    /// Stream byte order (`Little` or `Big`).
    pub endian: Endian,
    /// Image width in pixels (`0` if unset).
    pub width: u32,
    /// Image height in rows (`0` if unset).
    pub height: u32,
    /// Bits per sample (default `1`).
    pub bits_per_sample: u16,
    /// Samples per pixel (default `1`).
    pub samples_per_pixel: u16,
    /// Compression scheme.
    pub compression: Compression,
    /// Photometric interpretation if present.
    pub photometric: Option<Photometric>,
    /// Planar storage configuration.
    pub planar_config: PlanarConfig,
    /// Numeric sample format.
    pub sample_format: SampleFormat,
    /// Compression predictor.
    pub predictor: Predictor,
    /// Image orientation (`1..=8`, defaulting to `TopLeft`).
    pub orientation: Orientation,
    /// `true` when tile dimensions are configured.
    pub is_tiled: bool,
    /// Rows per strip (`u32::MAX` when unconfigured).
    pub rows_per_strip: u32,
    /// Tile width in pixels when tiled.
    pub tile_width: Option<u32>,
    /// Tile height in rows when tiled.
    pub tile_length: Option<u32>,
    /// Child `SubIFD` byte offsets.
    pub subifd_offsets: Vec<u64>,
    /// Linked EXIF IFD byte offset, if present.
    pub exif_offset: Option<u64>,
    /// Linked GPS IFD byte offset, if present.
    pub gps_offset: Option<u64>,
    /// Extracted GeoTIFF and GDAL tags.
    pub geotiff: GeoTiffTags,
}

impl DirectoryInfo {
    /// Captures a [`DirectoryInfo`] snapshot from the active directory of `pipe`.
    pub fn from_pipeline(pipe: &TiffPipeline) -> TiffResult<Self> {
        let doc = pipe.doc();
        let format = if doc.is_big_tiff() {
            TiffFormat::BigTiff
        } else {
            TiffFormat::Classic
        };
        let planar_raw =
            first_u16_defaulted(pipe, tags::TIFFTAG_PLANARCONFIG, tags::PLANARCONFIG_CONTIG);
        let planar_config = PlanarConfig::try_from(planar_raw)?;
        let pred_raw = first_u16_defaulted(pipe, tags::TIFFTAG_PREDICTOR, tags::PREDICTOR_NONE);
        let predictor = Predictor::try_from(pred_raw)?;
        let orient_raw =
            first_u16_defaulted(pipe, tags::TIFFTAG_ORIENTATION, tags::ORIENTATION_TOPLEFT);
        let orientation =
            Orientation::from_u16(orient_raw).ok_or_else(|| TiffError::InvalidTagValue {
                tag: tags::TIFFTAG_ORIENTATION,
                message: format!("Invalid Orientation {orient_raw}"),
            })?;
        let is_tiled = doc.is_tiled();
        let tile_width = if is_tiled {
            pipe.get_field(tags::TIFFTAG_TILEWIDTH)
                .and_then(|v| v.as_u32())
        } else {
            None
        };
        let tile_length = if is_tiled {
            pipe.get_field(tags::TIFFTAG_TILELENGTH)
                .and_then(|v| v.as_u32())
        } else {
            None
        };

        Ok(Self {
            directory_index: doc.current_directory(),
            offset: doc.current_dir_offset(),
            format,
            endian: doc.header().endian,
            width: pipe
                .get_field(tags::TIFFTAG_IMAGEWIDTH)
                .and_then(|v| v.as_u32())
                .unwrap_or(0),
            height: pipe
                .get_field(tags::TIFFTAG_IMAGELENGTH)
                .and_then(|v| v.as_u32())
                .unwrap_or(0),
            bits_per_sample: first_u16_defaulted(pipe, tags::TIFFTAG_BITSPERSAMPLE, 1),
            samples_per_pixel: first_u16_defaulted(pipe, tags::TIFFTAG_SAMPLESPERPIXEL, 1),
            compression: Compression::from_u16(first_u16_defaulted(
                pipe,
                tags::TIFFTAG_COMPRESSION,
                tags::COMPRESSION_NONE,
            )),
            photometric: pipe
                .get_field(tags::TIFFTAG_PHOTOMETRIC)
                .and_then(|v| v.as_u16())
                .map(Photometric::from_u16),
            planar_config,
            sample_format: SampleFormat::from_u16(first_u16_defaulted(
                pipe,
                tags::TIFFTAG_SAMPLEFORMAT,
                tags::SAMPLEFORMAT_UINT,
            )),
            predictor,
            orientation,
            is_tiled,
            rows_per_strip: pipe
                .get_field_defaulted(tags::TIFFTAG_ROWSPERSTRIP)
                .and_then(|v| v.as_u32())
                .unwrap_or(u32::MAX),
            tile_width,
            tile_length,
            subifd_offsets: extract_subifd_offsets(pipe),
            exif_offset: pipe
                .get_field(tags::TIFFTAG_EXIFIFD)
                .and_then(|v| v.as_u64()),
            gps_offset: pipe
                .get_field(tags::TIFFTAG_GPSIFD)
                .and_then(|v| v.as_u64()),
            geotiff: GeoTiffTags::from_pipeline(pipe),
        })
    }
}

pub(crate) struct ContigImageLayout {
    pub width: u32,
    pub height: u32,
    pub row_bytes: usize,
    pub total_bytes: usize,
    pub is_tiled: bool,
    pub rows_per_strip: u32,
    pub tile_width: u32,
    pub tile_length: u32,
    pub tile_row_bytes: usize,
    pub tile_total_bytes: usize,
    pub bits_per_pixel: usize,
}

impl ContigImageLayout {
    pub(crate) fn from_pipeline(pipe: &TiffPipeline, module: &'static str) -> TiffResult<Self> {
        let geom = pipe.doc().geometry()?;
        if geom.width == 0 || geom.length == 0 {
            return Err(TiffError::invalid_argument(
                module,
                "Image dimensions must be non-zero in %s",
            ));
        }
        if geom.planar_config == tags::PLANARCONFIG_SEPARATE && geom.samples_per_pixel > 1 {
            return Err(TiffError::Unsupported(
                "Full-image byte I/O requires contiguous or single-plane layout".into(),
            ));
        }
        if geom.photometric == tags::PHOTOMETRIC_YCBCR
            && geom.planar_config == tags::PLANARCONFIG_CONTIG
            && !pipe.doc().is_upsampled()
            && geom.ycbcr_subsampling != [1, 1]
        {
            return Err(TiffError::Unsupported(
                "Full-image byte I/O does not support subsampled packed YCbCr; use read_rgba() or chunk APIs"
                    .into(),
            ));
        }

        let row_bytes = checked_usize(pipe.scanline_size64()?, module)?;
        let total_bytes = row_bytes
            .checked_mul(geom.length as usize)
            .ok_or_else(|| TiffError::integer_overflow(module.to_owned()))?;
        let is_tiled = pipe.doc().is_tiled();
        if is_tiled {
            let tw = geom.tile_width;
            let tl = geom.tile_length;
            if tw == 0 || tl == 0 {
                return Err(TiffError::invalid_argument(
                    module,
                    "Non-zero tile dimensions required in %s",
                ));
            }
            let tile_total_bytes = checked_usize(pipe.tile_size64()?, module)?;
            let tile_row_bytes = tile_total_bytes / (tl as usize);
            let bits_per_pixel = if matches!(
                geom.compression,
                tags::COMPRESSION_PIXARLOG | tags::COMPRESSION_SGILOG | tags::COMPRESSION_SGILOG24
            ) {
                (row_bytes * 8) / (geom.width as usize)
            } else {
                usize::from(geom.bits_per_sample) * usize::from(geom.samples_per_pixel)
            };
            if !((tw as usize) * bits_per_pixel).is_multiple_of(8) {
                return Err(TiffError::Unsupported(
                    "Tiled full-image byte I/O requires byte-aligned tile widths".into(),
                ));
            }
            Ok(Self {
                width: geom.width,
                height: geom.length,
                row_bytes,
                total_bytes,
                is_tiled: true,
                rows_per_strip: 0,
                tile_width: tw,
                tile_length: tl,
                tile_row_bytes,
                tile_total_bytes,
                bits_per_pixel,
            })
        } else {
            let rps = if geom.rows_per_strip == 0 || geom.rows_per_strip == u32::MAX {
                geom.length
            } else {
                geom.rows_per_strip
            };
            Ok(Self {
                width: geom.width,
                height: geom.length,
                row_bytes,
                total_bytes,
                is_tiled: false,
                rows_per_strip: rps,
                tile_width: 0,
                tile_length: 0,
                tile_row_bytes: 0,
                tile_total_bytes: 0,
                bits_per_pixel: 0,
            })
        }
    }

    pub(crate) fn tile_grid(&self) -> (u32, u32) {
        (
            self.width.div_ceil(self.tile_width),
            self.height.div_ceil(self.tile_length),
        )
    }

    pub(crate) fn tile_copy_bounds(&self, tx: u32, ty: u32) -> (usize, usize, usize, usize) {
        let img_col_byte = ((tx as usize) * (self.tile_width as usize) * self.bits_per_pixel) / 8;
        let valid_w = (self.width - tx * self.tile_width).min(self.tile_width) as usize;
        let valid_row_bytes = (valid_w * self.bits_per_pixel).div_ceil(8);
        let y0 = (ty * self.tile_length) as usize;
        let valid_h = (self.height as usize - y0).min(self.tile_length as usize);
        (img_col_byte, valid_row_bytes, y0, valid_h)
    }
}
