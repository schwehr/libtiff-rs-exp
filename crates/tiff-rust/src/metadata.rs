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

pub(crate) fn decode_width(pipe: &TiffPipeline) -> Option<u32> {
    pipe.get_field(tags::TIFFTAG_IMAGEWIDTH)
        .and_then(|v| v.as_u32())
}

pub(crate) fn decode_height(pipe: &TiffPipeline) -> Option<u32> {
    pipe.get_field(tags::TIFFTAG_IMAGELENGTH)
        .and_then(|v| v.as_u32())
}

pub(crate) fn decode_bits_per_sample(pipe: &TiffPipeline) -> u16 {
    first_u16_defaulted(pipe, tags::TIFFTAG_BITSPERSAMPLE, 1)
}

pub(crate) fn decode_samples_per_pixel(pipe: &TiffPipeline) -> u16 {
    first_u16_defaulted(pipe, tags::TIFFTAG_SAMPLESPERPIXEL, 1)
}

pub(crate) fn decode_compression(pipe: &TiffPipeline) -> Compression {
    Compression::from_u16(first_u16_defaulted(
        pipe,
        tags::TIFFTAG_COMPRESSION,
        tags::COMPRESSION_NONE,
    ))
}

pub(crate) fn decode_photometric(pipe: &TiffPipeline) -> Option<Photometric> {
    pipe.get_field(tags::TIFFTAG_PHOTOMETRIC)
        .and_then(|v| v.as_u16())
        .map(Photometric::from_u16)
}

pub(crate) fn decode_planar_config(pipe: &TiffPipeline) -> PlanarConfig {
    PlanarConfig::from_u16(first_u16_defaulted(
        pipe,
        tags::TIFFTAG_PLANARCONFIG,
        tags::PLANARCONFIG_CONTIG,
    ))
}

pub(crate) fn decode_sample_format(pipe: &TiffPipeline) -> SampleFormat {
    SampleFormat::from_u16(first_u16_defaulted(
        pipe,
        tags::TIFFTAG_SAMPLEFORMAT,
        tags::SAMPLEFORMAT_UINT,
    ))
}

pub(crate) fn decode_predictor(pipe: &TiffPipeline) -> Predictor {
    Predictor::from_u16(first_u16_defaulted(
        pipe,
        tags::TIFFTAG_PREDICTOR,
        tags::PREDICTOR_NONE,
    ))
}

pub(crate) fn decode_orientation(pipe: &TiffPipeline) -> TiffResult<Orientation> {
    let raw = first_u16_defaulted(pipe, tags::TIFFTAG_ORIENTATION, tags::ORIENTATION_TOPLEFT);
    Orientation::from_u16(raw).ok_or_else(|| TiffError::InvalidTagValue {
        tag: tags::TIFFTAG_ORIENTATION,
        message: format!("Invalid Orientation {raw}"),
    })
}

pub(crate) fn decode_rows_per_strip(pipe: &TiffPipeline) -> u32 {
    pipe.get_field_defaulted(tags::TIFFTAG_ROWSPERSTRIP)
        .and_then(|v| v.as_u32())
        .unwrap_or(u32::MAX)
}

pub(crate) fn decode_tile_size(pipe: &TiffPipeline) -> Option<(u32, u32)> {
    if !pipe.doc().is_tiled() {
        return None;
    }
    match (
        pipe.get_field(tags::TIFFTAG_TILEWIDTH)
            .and_then(|v| v.as_u32()),
        pipe.get_field(tags::TIFFTAG_TILELENGTH)
            .and_then(|v| v.as_u32()),
    ) {
        (Some(tw), Some(tl)) => Some((tw, tl)),
        _ => None,
    }
}

pub(crate) const fn decode_format(pipe: &TiffPipeline) -> TiffFormat {
    if pipe.doc().is_big_tiff() {
        TiffFormat::BigTiff
    } else {
        TiffFormat::Classic
    }
}

pub(crate) fn decode_exif_offset(pipe: &TiffPipeline) -> Option<u64> {
    pipe.get_field(tags::TIFFTAG_EXIFIFD)
        .and_then(|v| v.as_u64())
}

pub(crate) fn decode_gps_offset(pipe: &TiffPipeline) -> Option<u64> {
    pipe.get_field(tags::TIFFTAG_GPSIFD)
        .and_then(|v| v.as_u64())
}

fn read_f64_vec(pipe: &TiffPipeline, tag: u32) -> Option<Vec<f64>> {
    let val = pipe.get_field(tag)?;
    match val.as_ref() {
        TagValue::Double(v) => Some(v.clone()),
        TagValue::Float(v) => Some(v.iter().map(|&x| f64::from(x)).collect()),
        _ => None,
    }
}

fn read_u16_vec_short_or_long(pipe: &TiffPipeline, tag: u32) -> Option<Vec<u16>> {
    let val = pipe.get_field(tag)?;
    match val.as_ref() {
        TagValue::Short(v) => Some(v.clone()),
        TagValue::Long(v) => v.iter().map(|&x| u16::try_from(x).ok()).collect(),
        _ => None,
    }
}

fn read_bytes_or_ascii(pipe: &TiffPipeline, tag: u32) -> Option<Vec<u8>> {
    let val = pipe.get_field(tag)?;
    match val.as_ref() {
        TagValue::Ascii(bytes) => {
            let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
            Some(bytes[..end].to_vec())
        }
        TagValue::Byte(bytes) | TagValue::Undefined(bytes) => Some(bytes.clone()),
        _ => None,
    }
}

/// Parsed entry from `GeoKeyDirectoryTag` (tag 34735).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeoKey {
    /// GeoTIFF key identifier (e.g., `1024` for `GTModelTypeGeoKey`).
    pub key_id: u16,
    /// TIFF tag storing the key value (`0` when stored inline in `value_offset`).
    pub tiff_tag_location: u16,
    /// Number of values in this key entry.
    pub count: u16,
    /// Inline value (`tiff_tag_location == 0`) or offset into the referenced tag.
    pub value_offset: u16,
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
    gdal_metadata: Option<Vec<u8>>,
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
            geo_key_directory: read_u16_vec_short_or_long(pipe, TIFFTAG_GEO_KEY_DIRECTORY),
            geo_double_params: read_f64_vec(pipe, TIFFTAG_GEO_DOUBLE_PARAMS),
            geo_ascii_params: pipe
                .get_field(TIFFTAG_GEO_ASCII_PARAMS)
                .and_then(|v| v.as_str().map(ToOwned::to_owned)),
            gdal_metadata: read_bytes_or_ascii(pipe, tags::TIFFTAG_GDAL_METADATA),
            gdal_nodata: pipe
                .get_field(tags::TIFFTAG_GDAL_NODATA)
                .and_then(|v| v.as_str().map(ToOwned::to_owned)),
        }
    }

    /// Writes all populated GeoTIFF and GDAL tags onto the active directory of `pipe`.
    pub(crate) fn apply_to_pipeline(&self, pipe: &mut TiffPipeline) -> TiffResult<()> {
        let gdal_meta_tv = self.gdal_metadata.as_ref().map(|bytes| {
            let mut out = bytes.clone();
            if !out.ends_with(&[0]) {
                out.push(0);
            }
            TagValue::Ascii(out)
        });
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
            (tags::TIFFTAG_GDAL_METADATA, gdal_meta_tv),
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

    /// Computes a 6-element GDAL-style affine GeoTransform `[x0, dx_col, dx_row, y0, dy_col, dy_row]`
    /// from `ModelTransformationTag` (16 elements) or `ModelPixelScaleTag` + single 6-element
    /// `ModelTiepointTag`.
    #[must_use]
    pub fn geo_transform(&self) -> Option<[f64; 6]> {
        if let Some(m) = self.transformation.as_deref() {
            if m.len() >= 16 {
                let gt = [m[3], m[0], m[1], m[7], m[4], m[5]];
                if gt.iter().all(|v| v.is_finite()) {
                    return Some(gt);
                }
            }
        }
        let scale = self.pixel_scale.as_deref()?;
        let tp = self.tiepoints.as_deref()?;
        if scale.len() >= 2 && tp.len() == 6 {
            let sx = scale[0];
            let sy = scale[1];
            let gt = [tp[3] - tp[0] * sx, sx, 0.0, tp[4] + tp[1] * sy, 0.0, -sy];
            if gt.iter().all(|v| v.is_finite()) {
                return Some(gt);
            }
        }
        None
    }

    /// Returns `GeoKeyDirectoryTag` (tag 34735) raw `u16` key array.
    #[must_use]
    pub fn geo_key_directory(&self) -> Option<&[u16]> {
        self.geo_key_directory.as_deref()
    }

    /// Iterates over validated [`GeoKey`] entries from `GeoKeyDirectoryTag` (tag 34735).
    ///
    /// Returns an empty iterator if the directory is absent, shorter than the 4-word header, has
    /// `KeyDirectoryVersion != 1`, or has a length inconsistent with `4 + 4 * NumberOfKeys`.
    pub fn geo_keys(&self) -> impl Iterator<Item = GeoKey> + '_ {
        let entries: &[u16] = match self.geo_key_directory.as_deref() {
            Some(words) if words.len() >= 4 && words[0] == 1 => {
                let count = usize::from(words[3]);
                let expected_len = 4 + count * 4;
                if words.len() == expected_len {
                    &words[4..expected_len]
                } else {
                    &[]
                }
            }
            _ => &[],
        };
        entries.chunks_exact(4).map(|c| GeoKey {
            key_id: c[0],
            tiff_tag_location: c[1],
            count: c[2],
            value_offset: c[3],
        })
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

    /// Returns `GDAL_METADATA` XML string (tag 42112) when valid UTF-8.
    #[must_use]
    pub fn gdal_metadata(&self) -> Option<&str> {
        self.gdal_metadata
            .as_deref()
            .and_then(|b| std::str::from_utf8(b).ok())
    }

    /// Returns raw `GDAL_METADATA` payload bytes (tag 42112), preserving non-UTF-8 payloads.
    #[must_use]
    pub fn gdal_metadata_bytes(&self) -> Option<&[u8]> {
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

    /// Sets `GDAL_METADATA` (tag 42112) from UTF-8 XML text.
    #[must_use]
    pub fn with_gdal_metadata(mut self, xml: impl Into<String>) -> Self {
        self.gdal_metadata = Some(xml.into().into_bytes());
        self
    }

    /// Sets `GDAL_METADATA` (tag 42112) from raw bytes.
    #[must_use]
    pub fn with_gdal_metadata_bytes(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.gdal_metadata = Some(bytes.into());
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
    /// Image width in pixels if `ImageWidth` is present.
    pub width: Option<u32>,
    /// Image height in rows if `ImageLength` is present.
    pub height: Option<u32>,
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
        let orientation = decode_orientation(pipe)?;
        let is_tiled = doc.is_tiled();
        let (tile_width, tile_length) = if is_tiled {
            (
                pipe.get_field(tags::TIFFTAG_TILEWIDTH)
                    .and_then(|v| v.as_u32()),
                pipe.get_field(tags::TIFFTAG_TILELENGTH)
                    .and_then(|v| v.as_u32()),
            )
        } else {
            (None, None)
        };

        Ok(Self {
            directory_index: doc.current_directory(),
            offset: doc.current_dir_offset(),
            format: decode_format(pipe),
            endian: doc.header().endian,
            width: decode_width(pipe),
            height: decode_height(pipe),
            bits_per_sample: decode_bits_per_sample(pipe),
            samples_per_pixel: decode_samples_per_pixel(pipe),
            compression: decode_compression(pipe),
            photometric: decode_photometric(pipe),
            planar_config: decode_planar_config(pipe),
            sample_format: decode_sample_format(pipe),
            predictor: decode_predictor(pipe),
            orientation,
            is_tiled,
            rows_per_strip: decode_rows_per_strip(pipe),
            tile_width,
            tile_length,
            subifd_offsets: extract_subifd_offsets(pipe),
            exif_offset: decode_exif_offset(pipe),
            gps_offset: decode_gps_offset(pipe),
            geotiff: GeoTiffTags::from_pipeline(pipe),
        })
    }
}

pub(crate) struct TileCopyBounds {
    pub img_col_byte: usize,
    pub valid_row_bytes: usize,
    pub y0: usize,
    pub valid_h: usize,
    pub is_edge: bool,
}

pub(crate) struct ImageByteLayout {
    pub width: u32,
    pub height: u32,
    pub planes: u16,
    pub row_bytes: usize,
    pub plane_bytes: usize,
    pub total_bytes: usize,
    pub is_tiled: bool,
    pub rows_per_strip: u32,
    pub strips_per_plane: u32,
    pub tile_width: u32,
    pub tile_length: u32,
    pub tiles_across: u32,
    pub tiles_down: u32,
    pub tiles_per_plane: u32,
    pub tile_row_bytes: usize,
    pub tile_total_bytes: usize,
    pub bits_per_plane_pixel: usize,
}

impl ImageByteLayout {
    pub(crate) fn from_pipeline(pipe: &TiffPipeline, module: &'static str) -> TiffResult<Self> {
        let geom = pipe.doc().geometry()?;
        if geom.width == 0 || geom.length == 0 {
            return Err(TiffError::invalid_argument(
                module,
                "Image dimensions must be non-zero",
            ));
        }
        if geom.samples_per_pixel == 0 || geom.bits_per_sample == 0 {
            return Err(TiffError::invalid_argument(
                module,
                "BitsPerSample and SamplesPerPixel must be non-zero",
            ));
        }
        if geom.image_depth > 1 {
            return Err(TiffError::Unsupported(
                "Full-image byte I/O does not support 3D ImageDepth > 1".into(),
            ));
        }
        let planes = match geom.planar_config {
            tags::PLANARCONFIG_CONTIG => 1,
            tags::PLANARCONFIG_SEPARATE => geom.samples_per_pixel,
            other => {
                return Err(TiffError::InvalidTagValue {
                    tag: tags::TIFFTAG_PLANARCONFIG,
                    message: format!("Invalid PlanarConfiguration {other}"),
                });
            }
        };
        if geom.photometric == tags::PHOTOMETRIC_YCBCR
            && !pipe.doc().is_upsampled()
            && geom.ycbcr_subsampling != [1, 1]
        {
            return Err(TiffError::Unsupported(
                "Full-image byte I/O does not support subsampled YCbCr; use read_rgba() or chunk APIs"
                    .into(),
            ));
        }

        let row_bytes = checked_usize(pipe.scanline_size64()?, module)?;
        let plane_bytes = row_bytes
            .checked_mul(geom.length as usize)
            .ok_or_else(|| TiffError::integer_overflow(module.to_owned()))?;
        let total_bytes = plane_bytes
            .checked_mul(usize::from(planes))
            .ok_or_else(|| TiffError::integer_overflow(module.to_owned()))?;
        let is_tiled = pipe.doc().is_tiled();
        if is_tiled {
            let tw = geom.tile_width;
            let tl = geom.tile_length;
            if tw == 0 || tl == 0 {
                return Err(TiffError::invalid_argument(
                    module,
                    "TileWidth and TileLength must be non-zero",
                ));
            }
            let tiles_across = geom.width.div_ceil(tw);
            let tiles_down = geom.length.div_ceil(tl);
            let tiles_per_plane = tiles_across
                .checked_mul(tiles_down)
                .ok_or_else(|| TiffError::integer_overflow(module.to_owned()))?;
            let _total_tiles = tiles_per_plane
                .checked_mul(u32::from(planes))
                .ok_or_else(|| TiffError::integer_overflow(module.to_owned()))?;
            let tile_total_bytes = checked_usize(pipe.tile_size64()?, module)?;
            let tile_row_bytes = tile_total_bytes / (tl as usize);
            let samples_in_plane = if geom.planar_config == tags::PLANARCONFIG_SEPARATE {
                1
            } else {
                geom.samples_per_pixel
            };
            let bits_per_plane_pixel = if matches!(
                geom.compression,
                tags::COMPRESSION_PIXARLOG | tags::COMPRESSION_SGILOG | tags::COMPRESSION_SGILOG24
            ) {
                let row_bits = (row_bytes as u128) * 8;
                (row_bits / u128::from(geom.width)) as usize
            } else {
                usize::from(geom.bits_per_sample) * usize::from(samples_in_plane)
            };
            let tile_row_bits = u128::from(tw) * (bits_per_plane_pixel as u128);
            if !tile_row_bits.is_multiple_of(8) {
                return Err(TiffError::Unsupported(
                    "Tiled full-image byte I/O requires byte-aligned tile widths".into(),
                ));
            }
            Ok(Self {
                width: geom.width,
                height: geom.length,
                planes,
                row_bytes,
                plane_bytes,
                total_bytes,
                is_tiled: true,
                rows_per_strip: 0,
                strips_per_plane: 0,
                tile_width: tw,
                tile_length: tl,
                tiles_across,
                tiles_down,
                tiles_per_plane,
                tile_row_bytes,
                tile_total_bytes,
                bits_per_plane_pixel,
            })
        } else {
            if geom.rows_per_strip == 0 {
                return Err(TiffError::InvalidTagValue {
                    tag: tags::TIFFTAG_ROWSPERSTRIP,
                    message: "RowsPerStrip must be non-zero".to_owned(),
                });
            }
            let rps = if geom.rows_per_strip == u32::MAX {
                geom.length
            } else {
                geom.rows_per_strip
            };
            let strips_per_plane = geom.length.div_ceil(rps);
            let _total_strips = strips_per_plane
                .checked_mul(u32::from(planes))
                .ok_or_else(|| TiffError::integer_overflow(module.to_owned()))?;
            Ok(Self {
                width: geom.width,
                height: geom.length,
                planes,
                row_bytes,
                plane_bytes,
                total_bytes,
                is_tiled: false,
                rows_per_strip: rps,
                strips_per_plane,
                tile_width: 0,
                tile_length: 0,
                tiles_across: 0,
                tiles_down: 0,
                tiles_per_plane: 0,
                tile_row_bytes: 0,
                tile_total_bytes: 0,
                bits_per_plane_pixel: 0,
            })
        }
    }

    pub(crate) fn plane_offset(&self, plane: u16) -> usize {
        usize::from(plane) * self.plane_bytes
    }

    pub(crate) fn strip_params(&self, plane: u16, strip_in_plane: u32) -> (u32, usize, usize) {
        let strip_idx = u32::from(plane) * self.strips_per_plane + strip_in_plane;
        let start_row = strip_in_plane * self.rows_per_strip;
        let rows = self
            .height
            .saturating_sub(start_row)
            .min(self.rows_per_strip);
        let pos = self.plane_offset(plane) + (start_row as usize) * self.row_bytes;
        let chunk_len = (rows as usize) * self.row_bytes;
        (strip_idx, pos, chunk_len)
    }

    pub(crate) fn tile_index(&self, plane: u16, tx: u32, ty: u32) -> u32 {
        u32::from(plane) * self.tiles_per_plane + ty * self.tiles_across + tx
    }

    pub(crate) fn tile_copy_bounds(&self, tx: u32, ty: u32) -> TileCopyBounds {
        let x0 = tx * self.tile_width;
        let col_bits = u128::from(x0) * (self.bits_per_plane_pixel as u128);
        let img_col_byte = (col_bits / 8) as usize;
        let valid_w = self.width.saturating_sub(x0).min(self.tile_width);
        let valid_bits = u128::from(valid_w) * (self.bits_per_plane_pixel as u128);
        let valid_row_bytes = valid_bits.div_ceil(8) as usize;
        let y0_u32 = ty * self.tile_length;
        let valid_h_u32 = self.height.saturating_sub(y0_u32).min(self.tile_length);
        let is_edge = valid_w < self.tile_width || valid_h_u32 < self.tile_length;
        TileCopyBounds {
            img_col_byte,
            valid_row_bytes,
            y0: y0_u32 as usize,
            valid_h: valid_h_u32 as usize,
            is_edge,
        }
    }
}
