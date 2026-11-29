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

//! Codec hook abstractions decoupling `tiff-io` directory operations from `tiff-codecs`.

use std::borrow::Cow;
use std::fmt;

use tiff_core::error::TiffResult;
use tiff_core::tags::{
    COMPRESSION_NONE, FILLORDER_MSB2LSB, PHOTOMETRIC_MINISBLACK, PLANARCONFIG_CONTIG,
    PREDICTOR_NONE, SAMPLEFORMAT_UINT,
};

use crate::geometry::ImageGeometry;

#[cfg(test)]
#[path = "codec_hooks_tests.rs"]
mod codec_hooks_tests;

/// Lightweight owned value passed across [`CodecHooks`] tag setters and getters.
///
/// Kept independent of `tag_value.rs` so `tiff-io` submodules remain cleanly layered.
#[derive(Debug, Clone, PartialEq)]
pub enum CodecFieldVal {
    /// 16-bit unsigned value.
    U16(u16),
    /// 32-bit unsigned value.
    U32(u32),
    /// 32-bit signed value (including codec pseudo-tag options such as `TIFFTAG_JPEGQUALITY`).
    I32(i32),
    /// 64-bit unsigned value.
    U64(u64),
    /// 64-bit IEEE floating-point value.
    F64(f64),
    /// Slice of 16-bit unsigned values.
    U16Slice(Vec<u16>),
    /// Arbitrary byte payload (e.g. `JPEGTables`, LERC parameters, ICC/custom blobs).
    Bytes(Vec<u8>),
}

impl CodecFieldVal {
    /// Returns the inner `u16` if this value is [`Self::U16`].
    pub const fn as_u16(&self) -> Option<u16> {
        match *self {
            Self::U16(v) => Some(v),
            _ => None,
        }
    }

    /// Returns the inner `u32` if this value is [`Self::U32`].
    pub const fn as_u32(&self) -> Option<u32> {
        match *self {
            Self::U32(v) => Some(v),
            _ => None,
        }
    }

    /// Returns the inner `i32` if this value is [`Self::I32`].
    pub const fn as_i32(&self) -> Option<i32> {
        match *self {
            Self::I32(v) => Some(v),
            _ => None,
        }
    }

    /// Returns the inner `u64` if this value is [`Self::U64`].
    pub const fn as_u64(&self) -> Option<u64> {
        match *self {
            Self::U64(v) => Some(v),
            _ => None,
        }
    }

    /// Returns the inner `f64` if this value is [`Self::F64`].
    pub const fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::F64(v) => Some(v),
            _ => None,
        }
    }

    /// Returns the inner slice if this value is [`Self::U16Slice`].
    pub fn as_u16_slice(&self) -> Option<&[u16]> {
        match self {
            Self::U16Slice(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    /// Returns the inner byte slice if this value is [`Self::Bytes`].
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(v) => Some(v.as_slice()),
            _ => None,
        }
    }
}

/// Snapshot of essential directory fields passed into [`CodecHooks`] during directory setup,
/// tag fixup, and encoding preparation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecDirSnapshot {
    /// Active compression scheme (`Compression`, tag 259).
    pub compression: u16,
    /// Image width in pixels (`ImageWidth`, tag 256).
    pub width: u32,
    /// Image length in rows (`ImageLength`, tag 257).
    pub length: u32,
    /// Image depth (`ImageDepth`, tag 32997).
    pub image_depth: u32,
    /// Tile width in pixels (`TileWidth`, tag 322).
    pub tile_width: u32,
    /// Tile length in rows (`TileLength`, tag 323).
    pub tile_length: u32,
    /// Tile depth (`TileDepth`, tag 32998).
    pub tile_depth: u32,
    /// Rows per strip (`RowsPerStrip`, tag 278).
    pub rows_per_strip: u32,
    /// Bits per sample (`BitsPerSample`, tag 258).
    pub bits_per_sample: u16,
    /// Samples per pixel (`SamplesPerPixel`, tag 277).
    pub samples_per_pixel: u16,
    /// Planar configuration (`PlanarConfig`, tag 284).
    pub planar_config: u16,
    /// Photometric interpretation (`PhotometricInterpretation`, tag 262).
    pub photometric: u16,
    /// Bit fill order (`FillOrder`, tag 266).
    pub fill_order: u16,
    /// Sample numeric format (`SampleFormat`, tag 339).
    pub sample_format: u16,
    /// Compression predictor (`Predictor`, tag 317).
    pub predictor: u16,
    /// YCbCr chroma subsampling factors (`[2, 2]` default).
    pub ycbcr_subsampling: [u16; 2],
    /// Optional `JPEGTables` stream (tag 347).
    pub jpeg_tables: Option<Vec<u8>>,
    /// Extra samples types (`ExtraSamples`, tag 338).
    pub extra_samples: Vec<u16>,
    /// `true` if the image uses tiled organization.
    pub is_tiled: bool,
    /// `true` if the underlying TIFF stream is big-endian (`'MM'`).
    pub is_big_endian: bool,
    /// `true` if the underlying TIFF stream is BigTIFF.
    pub is_big_tiff: bool,
    /// `true` if the stream is opened in a read-capable inspection mode.
    pub read_mode: bool,
    /// Precomputed scanline size in bytes (`0` if unavailable).
    pub scanline_size: u64,
    /// Precomputed nominal strip size in bytes (`0` if unavailable).
    pub strip_size: u64,
    /// Precomputed tile size in bytes (`0` if unavailable).
    pub tile_size: u64,
}

impl Default for CodecDirSnapshot {
    fn default() -> Self {
        Self {
            compression: COMPRESSION_NONE,
            width: 0,
            length: 0,
            image_depth: 1,
            tile_width: 0,
            tile_length: 0,
            tile_depth: 1,
            rows_per_strip: u32::MAX,
            bits_per_sample: 1,
            samples_per_pixel: 1,
            planar_config: PLANARCONFIG_CONTIG,
            photometric: PHOTOMETRIC_MINISBLACK,
            fill_order: FILLORDER_MSB2LSB,
            sample_format: SAMPLEFORMAT_UINT,
            predictor: PREDICTOR_NONE,
            ycbcr_subsampling: [2, 2],
            jpeg_tables: None,
            extra_samples: Vec::new(),
            is_tiled: false,
            is_big_endian: false,
            is_big_tiff: false,
            read_mode: true,
            scanline_size: 0,
            strip_size: 0,
            tile_size: 0,
        }
    }
}

impl CodecDirSnapshot {
    /// Builds a [`CodecDirSnapshot`] populated from an [`ImageGeometry`].
    pub fn from_geometry(geom: &ImageGeometry) -> Self {
        Self {
            compression: geom.compression,
            width: geom.width,
            length: geom.length,
            image_depth: geom.image_depth,
            tile_width: geom.tile_width,
            tile_length: geom.tile_length,
            tile_depth: geom.tile_depth,
            rows_per_strip: geom.rows_per_strip,
            bits_per_sample: geom.bits_per_sample,
            samples_per_pixel: geom.samples_per_pixel,
            planar_config: geom.planar_config,
            photometric: geom.photometric,
            sample_format: geom.sample_format,
            ycbcr_subsampling: geom.ycbcr_subsampling,
            is_tiled: geom.is_tiled(),
            ..Default::default()
        }
    }

    /// Extracts an [`ImageGeometry`] matching the fields in this snapshot.
    pub fn to_geometry(&self) -> ImageGeometry {
        ImageGeometry {
            width: self.width,
            length: self.length,
            image_depth: self.image_depth,
            bits_per_sample: self.bits_per_sample,
            samples_per_pixel: self.samples_per_pixel,
            planar_config: self.planar_config,
            tile_width: self.tile_width,
            tile_length: self.tile_length,
            tile_depth: self.tile_depth,
            rows_per_strip: self.rows_per_strip,
            photometric: self.photometric,
            ycbcr_subsampling: self.ycbcr_subsampling,
            sample_format: self.sample_format,
            compression: self.compression,
        }
    }
}

/// Descriptive metadata for a compression codec (`TIFFCodec` equivalent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecInfo {
    /// Human-readable codec name (e.g. `"LZW"`, `"Deflate"`).
    pub name: Cow<'static, str>,
    /// Numeric `COMPRESSION_*` tag scheme.
    pub scheme: u16,
    /// Whether the codec is actively configured (`TIFFIsCODECConfigured`).
    pub is_configured: bool,
}

/// Directory-level codec lifecycle and pseudo-tag hooks implemented by `tiff-codecs`.
pub trait CodecHooks: Send {
    /// Returns the numeric `COMPRESSION_*` scheme handled by this instance.
    fn scheme(&self) -> u16;

    /// Returns the human-readable codec name.
    fn name(&self) -> &str;

    /// Prepares codec state for decoding (`tif_setupdecode`).
    fn setup_decode(&mut self, _dir: &CodecDirSnapshot) -> TiffResult<()> {
        Ok(())
    }

    /// Prepares codec state for encoding (`tif_setupencode`).
    fn setup_encode(&mut self, _dir: &CodecDirSnapshot) -> TiffResult<()> {
        Ok(())
    }

    /// Applies codec-specific tag fixups after reading or before writing (`tif_fixuptags`).
    fn fixup_tags(&mut self, _dir: &mut CodecDirSnapshot) -> TiffResult<()> {
        Ok(())
    }

    /// Sets a codec-owned tag or pseudo-tag; returns `Ok(true)` if handled by the codec.
    fn vset_field(&mut self, _tag: u32, _val: CodecFieldVal) -> TiffResult<bool> {
        Ok(false)
    }

    /// Retrieves a codec-owned tag or pseudo-tag value if present.
    fn vget_field(&self, _tag: u32) -> Option<CodecFieldVal> {
        None
    }

    /// Appends codec-specific state during `TIFFPrintDirectory` (`tif_printdir`).
    fn print_dir(&self, _out: &mut dyn fmt::Write, _flags: u32) -> fmt::Result {
        Ok(())
    }

    /// Initializes encoding state before writing a plane/sample (`tif_preencode`).
    fn pre_encode(&mut self, _sample: u16, _dir: &CodecDirSnapshot) -> TiffResult<()> {
        Ok(())
    }

    /// Finalizes encoding state at end of strip/tile/image (`tif_postencode`).
    fn post_encode(&mut self) -> TiffResult<()> {
        Ok(())
    }

    /// Releases codec scratch state on directory reset or close (`tif_cleanup`).
    fn cleanup(&mut self) {}

    /// Computes codec-preferred default `RowsPerStrip` (`tif_defstripsize`).
    fn default_strip_size(&self, s: u32) -> u32 {
        s
    }

    /// Returns `true` if the codec upsamples subsampled output (e.g. JPEG `JPEGCOLORMODE_RGB`).
    fn is_upsampled(&self) -> bool {
        false
    }

    /// Returns `true` if the codec supports encoding.
    fn can_encode(&self) -> bool {
        true
    }

    /// Returns `true` if the codec supports decoding.
    fn can_decode(&self) -> bool {
        true
    }
}

/// Factory interface allowing `tiff-io` to instantiate codec hooks without depending on `tiff-codecs`.
pub trait CodecFactory: Send + Sync {
    /// Creates a fresh [`CodecHooks`] state object for `scheme`, if supported.
    fn create_hooks(&self, scheme: u16) -> Option<Box<dyn CodecHooks>>;

    /// Queries metadata for `scheme` (`TIFFFindCODEC`).
    fn find_codec(&self, scheme: u16) -> Option<CodecInfo>;

    /// Returns `true` if `scheme` is actively configured (`TIFFIsCODECConfigured`).
    fn is_configured(&self, scheme: u16) -> bool {
        self.find_codec(scheme)
            .is_some_and(|info| info.is_configured)
    }
}

/// Default no-op [`CodecHooks`] implementation (for `COMPRESSION_NONE` or standalone `tiff-io`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoopCodecHooks {
    scheme: u16,
    name: Cow<'static, str>,
}

impl Default for NoopCodecHooks {
    fn default() -> Self {
        Self::new(COMPRESSION_NONE, "None")
    }
}

impl NoopCodecHooks {
    /// Creates a [`NoopCodecHooks`] labeled with `scheme` and `name`.
    pub fn new(scheme: u16, name: impl Into<Cow<'static, str>>) -> Self {
        Self {
            scheme,
            name: name.into(),
        }
    }
}

impl CodecHooks for NoopCodecHooks {
    fn scheme(&self) -> u16 {
        self.scheme
    }

    fn name(&self) -> &str {
        &self.name
    }
}

/// No-op [`CodecFactory`] returning `None` for all schemes (used by standalone `tiff-io` callers).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopCodecFactory;

impl CodecFactory for NoopCodecFactory {
    fn create_hooks(&self, _scheme: u16) -> Option<Box<dyn CodecHooks>> {
        None
    }

    fn find_codec(&self, _scheme: u16) -> Option<CodecInfo> {
        None
    }
}
