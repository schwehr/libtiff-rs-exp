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

use tiff_core::alloc::{AllocTracker, OpenOptions};
use tiff_core::error::{Diagnostic, TiffError, TiffResult};
use tiff_core::tags::{
    COMPRESSION_NONE, FILLORDER_MSB2LSB, PHOTOMETRIC_MINISBLACK, PLANARCONFIG_CONTIG,
    PREDICTOR_NONE, SAMPLEFORMAT_UINT,
};

use crate::field::{FieldDescriptor, SetGetFieldType};
use crate::geometry::ImageGeometry;
use crate::tag_value::TagValue;

#[cfg(test)]
#[path = "codec_hooks_tests.rs"]
mod codec_hooks_tests;

/// Lightweight owned value passed across [`CodecHooks`] tag setters and getters.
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
    /// NUL-terminated ASCII byte payload (preserving multi-NUL segments).
    Ascii(Vec<u8>),
    /// Slice of 16-bit unsigned values.
    U16Slice(Vec<u16>),
    /// Slice of 32-bit unsigned values (e.g. `LercParameters`).
    U32Slice(Vec<u32>),
    /// Slice of 64-bit unsigned values (e.g. BigTIFF `JpegQTables` / `JpegDcTables`).
    U64Slice(Vec<u64>),
    /// Slice of 32-bit IEEE floating-point values.
    F32Slice(Vec<f32>),
    /// Slice of 64-bit IEEE floating-point values.
    F64Slice(Vec<f64>),
    /// Arbitrary binary byte payload (e.g. `JPEGTables`, ICC/custom blobs).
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

    /// Returns the inner raw ASCII byte slice if this value is [`Self::Ascii`].
    pub fn as_ascii(&self) -> Option<&[u8]> {
        match self {
            Self::Ascii(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    /// Returns the first NUL-terminated UTF-8 string if this value is [`Self::Ascii`].
    pub fn as_str(&self) -> Option<&str> {
        let Self::Ascii(bytes) = self else {
            return None;
        };
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        std::str::from_utf8(&bytes[..end]).ok()
    }

    /// Returns the inner slice if this value is [`Self::U16Slice`].
    pub fn as_u16_slice(&self) -> Option<&[u16]> {
        match self {
            Self::U16Slice(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    /// Returns the inner slice if this value is [`Self::U32Slice`].
    pub fn as_u32_slice(&self) -> Option<&[u32]> {
        match self {
            Self::U32Slice(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    /// Returns the inner slice if this value is [`Self::U64Slice`].
    pub fn as_u64_slice(&self) -> Option<&[u64]> {
        match self {
            Self::U64Slice(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    /// Returns the inner slice if this value is [`Self::F32Slice`].
    pub fn as_f32_slice(&self) -> Option<&[f32]> {
        match self {
            Self::F32Slice(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    /// Returns the inner slice if this value is [`Self::F64Slice`].
    pub fn as_f64_slice(&self) -> Option<&[f64]> {
        match self {
            Self::F64Slice(v) => Some(v.as_slice()),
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

    /// Converts a [`TagValue`] into a [`CodecFieldVal`] guided by an optional
    /// [`SetGetFieldType`] hint, falling back to structural matching when the hint is absent or
    /// incompatible.
    pub fn from_tag_value(val: &TagValue, sg_hint: Option<SetGetFieldType>) -> Option<Self> {
        if let Some(sg) = sg_hint {
            let hinted = match sg {
                SetGetFieldType::Int
                | SetGetFieldType::Sint8
                | SetGetFieldType::Sint16
                | SetGetFieldType::Sint32
                | SetGetFieldType::Sint64 => val.as_i32().map(Self::I32),
                SetGetFieldType::Uint8
                | SetGetFieldType::C0Uint8
                | SetGetFieldType::C16Uint8
                | SetGetFieldType::C32Uint8
                | SetGetFieldType::C0Sint8
                | SetGetFieldType::C16Sint8
                | SetGetFieldType::C32Sint8 => match val {
                    TagValue::Byte(v) | TagValue::Undefined(v) => Some(Self::Bytes(v.clone())),
                    TagValue::SByte(v) => {
                        Some(Self::Bytes(v.iter().map(|&b| b as u8).collect()))
                    }
                    _ => None,
                },
                SetGetFieldType::Uint16 => val.as_u16().map(Self::U16),
                SetGetFieldType::Uint16Pair
                | SetGetFieldType::C0Uint16
                | SetGetFieldType::C16Uint16
                | SetGetFieldType::C32Uint16
                | SetGetFieldType::C0Sint16
                | SetGetFieldType::C16Sint16
                | SetGetFieldType::C32Sint16 => match val {
                    TagValue::Short(v) => Some(Self::U16Slice(v.clone())),
                    _ => val.as_u16().map(|v| Self::U16Slice(vec![v])),
                },
                SetGetFieldType::Uint32 => val.as_u32().map(Self::U32),
                SetGetFieldType::C0Uint32
                | SetGetFieldType::C16Uint32
                | SetGetFieldType::C32Uint32
                | SetGetFieldType::C0Sint32
                | SetGetFieldType::C16Sint32
                | SetGetFieldType::C32Sint32 => match val {
                    TagValue::Long(v) | TagValue::Ifd(v) => Some(Self::U32Slice(v.clone())),
                    _ => val.as_u32().map(|v| Self::U32Slice(vec![v])),
                },
                SetGetFieldType::Uint64 | SetGetFieldType::Ifd8 => val.as_u64().map(Self::U64),
                SetGetFieldType::C0Uint64
                | SetGetFieldType::C16Uint64
                | SetGetFieldType::C32Uint64
                | SetGetFieldType::C0Ifd8
                | SetGetFieldType::C16Ifd8
                | SetGetFieldType::C32Ifd8
                | SetGetFieldType::C0Sint64
                | SetGetFieldType::C16Sint64
                | SetGetFieldType::C32Sint64 => match val {
                    TagValue::Long8(v) | TagValue::Ifd8(v) => Some(Self::U64Slice(v.clone())),
                    TagValue::Long(v) | TagValue::Ifd(v) => Some(Self::U32Slice(v.clone())),
                    _ => val.as_u64().map(|v| Self::U64Slice(vec![v])),
                },
                SetGetFieldType::Float | SetGetFieldType::Double => val.as_f64().map(Self::F64),
                SetGetFieldType::C0Float
                | SetGetFieldType::C16Float
                | SetGetFieldType::C32Float => match val {
                    TagValue::Float(v) => Some(Self::F32Slice(v.clone())),
                    _ => val.as_f64().map(|v| Self::F32Slice(vec![v as f32])),
                },
                SetGetFieldType::C0Double
                | SetGetFieldType::C16Double
                | SetGetFieldType::C32Double => match val {
                    TagValue::Double(v) => Some(Self::F64Slice(v.clone())),
                    _ => val.as_f64().map(|v| Self::F64Slice(vec![v])),
                },
                SetGetFieldType::Ascii
                | SetGetFieldType::C0Ascii
                | SetGetFieldType::C16Ascii
                | SetGetFieldType::C32Ascii => match val {
                    TagValue::Ascii(v) => Some(Self::Ascii(v.clone())),
                    _ => None,
                },
                SetGetFieldType::Undefined | SetGetFieldType::Other => None,
            };
            if hinted.is_some() {
                return hinted;
            }
        }
        match val {
            TagValue::Short(v) if v.len() == 1 => Some(Self::U16(v[0])),
            TagValue::Short(v) => Some(Self::U16Slice(v.clone())),
            TagValue::Long(v) | TagValue::Ifd(v) if v.len() == 1 => Some(Self::U32(v[0])),
            TagValue::Long(v) | TagValue::Ifd(v) => Some(Self::U32Slice(v.clone())),
            TagValue::SLong(v) if v.len() == 1 => Some(Self::I32(v[0])),
            TagValue::Long8(v) | TagValue::Ifd8(v) if v.len() == 1 => Some(Self::U64(v[0])),
            TagValue::Long8(v) | TagValue::Ifd8(v) => Some(Self::U64Slice(v.clone())),
            TagValue::Double(v) if v.len() == 1 => Some(Self::F64(v[0])),
            TagValue::Double(v) => Some(Self::F64Slice(v.clone())),
            TagValue::Float(v) if v.len() == 1 => Some(Self::F64(f64::from(v[0]))),
            TagValue::Float(v) => Some(Self::F32Slice(v.clone())),
            TagValue::Ascii(v) => Some(Self::Ascii(v.clone())),
            TagValue::Byte(v) | TagValue::Undefined(v) => Some(Self::Bytes(v.clone())),
            _ => None,
        }
    }

    /// Converts this codec field value into its canonical [`TagValue`] representation.
    pub fn into_tag_value(self) -> TagValue {
        match self {
            Self::U16(v) => TagValue::Short(vec![v]),
            Self::U32(v) => TagValue::Long(vec![v]),
            Self::I32(v) => TagValue::SLong(vec![v]),
            Self::U64(v) => TagValue::Long8(vec![v]),
            Self::F64(v) => TagValue::Double(vec![v]),
            Self::Ascii(v) => TagValue::Ascii(v),
            Self::U16Slice(v) => TagValue::Short(v),
            Self::U32Slice(v) => TagValue::Long(v),
            Self::U64Slice(v) => TagValue::Long8(v),
            Self::F32Slice(v) => TagValue::Float(v),
            Self::F64Slice(v) => TagValue::Double(v),
            Self::Bytes(v) => TagValue::Undefined(v),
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
    /// `true` when the active codec upsamples subsampled chroma output (e.g. `JPEGCOLORMODE_RGB`).
    ///
    /// When set, [`Self::upsampled_scanline_size64`] and [`ImageGeometry::scanline_size64_upsampled`]
    /// compute the unpacked RGB scanline byte width instead of the packed YCbCr width.
    pub is_upsampled: bool,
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
            is_upsampled: false,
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

    /// Computes scanline byte size accounting for [`Self::is_upsampled`] (`TIFFScanlineSize64`).
    ///
    /// When `is_upsampled` is `true` (e.g. JPEG with `JPEGCOLORMODE_RGB`), returns the upsampled
    /// sample row size instead of the subsampled YCbCr packed block row size.
    pub fn upsampled_scanline_size64(&self) -> TiffResult<u64> {
        self.to_geometry().scanline_size64_upsampled(self.is_upsampled)
    }
}

/// Positional stream, strile array, diagnostic, and allocation context supplied to
/// [`CodecHooks::fixup_tags_with_io`] and [`CodecHooks::setup_decode_with_io`].
pub trait CodecIoContext {
    /// Reads up to `buf.len()` raw bytes starting at byte `offset` from the underlying stream.
    fn read_raw_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize>;

    /// Returns the number of configured strip/tile entries (`0` when unset or deferred).
    fn strile_count(&self) -> u64 {
        0
    }

    /// Returns the byte offset of strip or tile `index`.
    fn strile_offset(&mut self, index: u64) -> TiffResult<u64>;

    /// Returns the byte count of strip or tile `index`.
    fn strile_byte_count(&mut self, index: u64) -> TiffResult<u64>;

    /// Emits a structured warning or error diagnostic (`TIFFWarningExtR` / `TIFFErrorExtR`).
    fn emit_diagnostic(&self, diag: &Diagnostic);

    /// Returns the live [`AllocTracker`] used to bound codec allocations.
    fn tracker(&mut self) -> &mut AllocTracker;
}

/// No-op [`CodecIoContext`] for unit tests and callers without an active I/O stream.
#[derive(Debug, Default)]
pub struct NoopCodecIoContext {
    tracker: AllocTracker,
}

impl NoopCodecIoContext {
    /// Creates a [`NoopCodecIoContext`] backed by an unlimited [`AllocTracker`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`NoopCodecIoContext`] with an explicit [`AllocTracker`].
    pub fn with_tracker(tracker: AllocTracker) -> Self {
        Self { tracker }
    }
}

impl CodecIoContext for NoopCodecIoContext {
    fn read_raw_at(&mut self, _offset: u64, _buf: &mut [u8]) -> TiffResult<usize> {
        Err(TiffError::Unsupported(
            "Raw stream read is unavailable in NoopCodecIoContext".into(),
        ))
    }

    fn strile_count(&self) -> u64 {
        0
    }

    fn strile_offset(&mut self, _index: u64) -> TiffResult<u64> {
        Err(TiffError::Unsupported(
            "Strile offset lookup is unavailable in NoopCodecIoContext".into(),
        ))
    }

    fn strile_byte_count(&mut self, _index: u64) -> TiffResult<u64> {
        Err(TiffError::Unsupported(
            "Strile byte count lookup is unavailable in NoopCodecIoContext".into(),
        ))
    }

    fn emit_diagnostic(&self, _diag: &Diagnostic) {}

    fn tracker(&mut self) -> &mut AllocTracker {
        &mut self.tracker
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
pub trait CodecHooks: Send + 'static {
    /// Returns the numeric `COMPRESSION_*` scheme handled by this instance.
    fn scheme(&self) -> u16;

    /// Returns the human-readable codec name.
    fn name(&self) -> &str;

    /// Returns a shared [`Any`](std::any::Any) reference when concrete downcasting is supported.
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }

    /// Returns a mutable [`Any`](std::any::Any) reference when concrete downcasting is supported.
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        None
    }

    /// Prepares codec state for decoding (`tif_setupdecode`).
    fn setup_decode(&mut self, _dir: &CodecDirSnapshot) -> TiffResult<()> {
        Ok(())
    }

    /// Prepares codec state for decoding with raw stream/strile access (used e.g. by OJPEG/JPEG).
    ///
    /// Default implementation delegates to [`Self::setup_decode`].
    fn setup_decode_with_io(
        &mut self,
        dir: &CodecDirSnapshot,
        _io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        self.setup_decode(dir)
    }

    /// Prepares codec state for encoding (`tif_setupencode`).
    fn setup_encode(&mut self, _dir: &CodecDirSnapshot) -> TiffResult<()> {
        Ok(())
    }

    /// Applies codec-specific tag fixups after reading or before writing (`tif_fixuptags`).
    fn fixup_tags(&mut self, _dir: &mut CodecDirSnapshot) -> TiffResult<()> {
        Ok(())
    }

    /// Applies codec-specific tag fixups with raw stream/strile access (used e.g. to inspect
    /// JPEG SOF subsampling or OJPEG tables before decoding).
    ///
    /// Default implementation delegates to [`Self::fixup_tags`].
    fn fixup_tags_with_io(
        &mut self,
        dir: &mut CodecDirSnapshot,
        _io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        self.fixup_tags(dir)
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

    /// Computes codec-preferred default `RowsPerStrip` from parent nominal value `s` (`tif_defstripsize`).
    ///
    /// Codecs such as JPEG override this to round `s` to MCU vertical alignment (`8 * v_sampling`).
    fn default_strip_size(&self, s: u32) -> u32 {
        s
    }

    /// Computes codec-preferred default tile dimensions from parent nominal `(w, l)` (`tif_deftilesize`).
    ///
    /// Codecs such as JPEG override this to align tile dimensions to MCU block multiples.
    fn default_tile_size(&self, w: u32, l: u32) -> (u32, u32) {
        (w, l)
    }

    /// Returns codec-specific field descriptors merged when this scheme becomes active.
    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        &[]
    }

    /// Returns linked directory `(tag, value)` updates to persist after a codec/pseudo-tag
    /// `vset_field` succeeds (e.g. LERC pseudo-tags syncing `TIFFTAG_LERC_PARAMETERS`).
    fn linked_dir_fields(&self, _tag: u32, _dir: &CodecDirSnapshot) -> Vec<(u32, TagValue)> {
        Vec::new()
    }

    /// Returns directory `(tag, value)` updates to persist before pre-write codec
    /// `fixup_tags_with_io` runs when encoding/writing a directory.
    fn pre_write_dir_fields(&self, _dir: &CodecDirSnapshot) -> Vec<(u32, TagValue)> {
        Vec::new()
    }

    /// Returns an upper bound on compression expansion ratio for buffer sizing
    /// (`TIFFGetMaxCompressionRatio`), or `0` when codec-unspecified.
    fn max_compression_ratio(&self, _dir: &CodecDirSnapshot) -> u64 {
        0
    }

    /// Returns `true` if the codec upsamples subsampled output (e.g. JPEG `JPEGCOLORMODE_RGB`),
    /// causing scanline/strip/tile sizes to reflect unpacked RGB bytes (`TIFFIsUpSampled`).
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

    /// Creates a fresh [`CodecHooks`] state object for `scheme` configured with `options`.
    fn create_hooks_with_options(
        &self,
        scheme: u16,
        _options: &OpenOptions,
    ) -> Option<Box<dyn CodecHooks>> {
        self.create_hooks(scheme)
    }

    /// Queries metadata for `scheme` (`TIFFFindCODEC`).
    fn find_codec(&self, scheme: u16) -> Option<CodecInfo>;

    /// Returns `true` if `scheme` is actively configured (`TIFFIsCODECConfigured`).
    fn is_configured(&self, scheme: u16) -> bool {
        self.find_codec(scheme)
            .is_some_and(|info| info.is_configured)
    }
}

/// Fail-closed [`CodecHooks`] for unconfigured or unknown compression schemes (`_TIFFNoCodec` /
/// `NotConfigured` equivalent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotConfiguredCodecHooks {
    scheme: u16,
    name: Cow<'static, str>,
}

impl NotConfiguredCodecHooks {
    /// Creates a [`NotConfiguredCodecHooks`] labeled with `scheme` and `name`.
    pub fn new(scheme: u16, name: impl Into<Cow<'static, str>>) -> Self {
        Self {
            scheme,
            name: name.into(),
        }
    }

    fn not_configured_err(&self) -> TiffError {
        TiffError::Unsupported(format!("{} compression support is not configured", self.name))
    }
}

impl CodecHooks for NotConfiguredCodecHooks {
    fn scheme(&self) -> u16 {
        self.scheme
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn setup_decode(&mut self, _dir: &CodecDirSnapshot) -> TiffResult<()> {
        Err(self.not_configured_err())
    }

    fn setup_encode(&mut self, _dir: &CodecDirSnapshot) -> TiffResult<()> {
        Err(self.not_configured_err())
    }

    fn fixup_tags(&mut self, _dir: &mut CodecDirSnapshot) -> TiffResult<()> {
        Err(self.not_configured_err())
    }

    fn pre_encode(&mut self, _sample: u16, _dir: &CodecDirSnapshot) -> TiffResult<()> {
        Err(self.not_configured_err())
    }

    fn post_encode(&mut self) -> TiffResult<()> {
        Err(self.not_configured_err())
    }

    fn can_encode(&self) -> bool {
        false
    }

    fn can_decode(&self) -> bool {
        false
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
