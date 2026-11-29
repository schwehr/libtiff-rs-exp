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

//! Strongly-typed TIFF enums, open configuration builder, and decoded RGBA buffer.

use std::fmt;
use std::sync::Arc;

use tiff_codecs::{CodecRegistry, CompressionBombGuard, TiffPipeline};
use tiff_core::alloc::{AllocTracker, OpenOptions};
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags;
use tiff_io::directory::TiffDocument;
use tiff_io::header::Endian;
use tiff_io::stream::{DiagnosticHandler, NoopDiagnosticHandler, TiffIo};
use tiff_rgba::Orientation;

#[cfg(test)]
#[path = "types_tests.rs"]
mod types_tests;

/// TIFF compression scheme (`TIFFTAG_COMPRESSION`, tag 259).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Compression {
    /// Uncompressed (`COMPRESSION_NONE`, 1).
    #[default]
    None,
    /// CCITT modified Huffman RLE (`COMPRESSION_CCITTRLE`, 2).
    CcittRle,
    /// CCITT Group 3 fax (`COMPRESSION_CCITTFAX3`, 3).
    CcittFax3,
    /// CCITT Group 4 fax (`COMPRESSION_CCITTFAX4`, 4).
    CcittFax4,
    /// Lempel-Ziv & Welch (`COMPRESSION_LZW`, 5).
    Lzw,
    /// Old-style JPEG (`COMPRESSION_OJPEG`, 6).
    Ojpeg,
    /// JPEG DCT (`COMPRESSION_JPEG`, 7).
    Jpeg,
    /// Adobe Deflate (`COMPRESSION_ADOBE_DEFLATE`, 8).
    AdobeDeflate,
    /// Legacy Deflate (`COMPRESSION_DEFLATE`, 32946).
    Deflate,
    /// NeXT 2-bit RLE (`COMPRESSION_NEXT`, 32766).
    Next,
    /// CCITT RLE with word alignment (`COMPRESSION_CCITTRLEW`, 32771).
    CcittRlew,
    /// Macintosh PackBits RLE (`COMPRESSION_PACKBITS`, 32773).
    PackBits,
    /// ThunderScan 4-bit RLE (`COMPRESSION_THUNDERSCAN`, 32809).
    ThunderScan,
    /// Pixar companded 11-bit ZIP (`COMPRESSION_PIXARLOG`, 32909).
    PixarLog,
    /// SGI Log Luminance RLE (`COMPRESSION_SGILOG`, 34676).
    SgiLog,
    /// SGI Log 24-bit packed (`COMPRESSION_SGILOG24`, 34677).
    SgiLog24,
    /// LZMA2 (`COMPRESSION_LZMA`, 34925).
    Lzma,
    /// ESRI LERC (`COMPRESSION_LERC`, 34887).
    Lerc,
    /// ISO JBIG (`COMPRESSION_JBIG`, 34661).
    Jbig,
    /// Zstandard (`COMPRESSION_ZSTD`, 50000).
    Zstd,
    /// WebP (`COMPRESSION_WEBP`, 50001).
    Webp,
    /// Any other numeric compression scheme ID.
    Custom(u16),
}

impl Compression {
    /// Converts a raw 16-bit TIFF compression scheme ID into [`Compression`].
    #[must_use]
    pub const fn from_u16(value: u16) -> Self {
        match value {
            tags::COMPRESSION_NONE => Self::None,
            tags::COMPRESSION_CCITTRLE => Self::CcittRle,
            tags::COMPRESSION_CCITTFAX3 => Self::CcittFax3,
            tags::COMPRESSION_CCITTFAX4 => Self::CcittFax4,
            tags::COMPRESSION_LZW => Self::Lzw,
            tags::COMPRESSION_OJPEG => Self::Ojpeg,
            tags::COMPRESSION_JPEG => Self::Jpeg,
            tags::COMPRESSION_ADOBE_DEFLATE => Self::AdobeDeflate,
            tags::COMPRESSION_DEFLATE => Self::Deflate,
            tags::COMPRESSION_NEXT => Self::Next,
            tags::COMPRESSION_CCITTRLEW => Self::CcittRlew,
            tags::COMPRESSION_PACKBITS => Self::PackBits,
            tags::COMPRESSION_THUNDERSCAN => Self::ThunderScan,
            tags::COMPRESSION_PIXARLOG => Self::PixarLog,
            tags::COMPRESSION_SGILOG => Self::SgiLog,
            tags::COMPRESSION_SGILOG24 => Self::SgiLog24,
            tags::COMPRESSION_LZMA => Self::Lzma,
            tags::COMPRESSION_LERC => Self::Lerc,
            tags::COMPRESSION_JBIG => Self::Jbig,
            tags::COMPRESSION_ZSTD => Self::Zstd,
            tags::COMPRESSION_WEBP => Self::Webp,
            other => Self::Custom(other),
        }
    }

    /// Returns the raw 16-bit TIFF compression scheme ID.
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        match self {
            Self::None => tags::COMPRESSION_NONE,
            Self::CcittRle => tags::COMPRESSION_CCITTRLE,
            Self::CcittFax3 => tags::COMPRESSION_CCITTFAX3,
            Self::CcittFax4 => tags::COMPRESSION_CCITTFAX4,
            Self::Lzw => tags::COMPRESSION_LZW,
            Self::Ojpeg => tags::COMPRESSION_OJPEG,
            Self::Jpeg => tags::COMPRESSION_JPEG,
            Self::AdobeDeflate => tags::COMPRESSION_ADOBE_DEFLATE,
            Self::Deflate => tags::COMPRESSION_DEFLATE,
            Self::Next => tags::COMPRESSION_NEXT,
            Self::CcittRlew => tags::COMPRESSION_CCITTRLEW,
            Self::PackBits => tags::COMPRESSION_PACKBITS,
            Self::ThunderScan => tags::COMPRESSION_THUNDERSCAN,
            Self::PixarLog => tags::COMPRESSION_PIXARLOG,
            Self::SgiLog => tags::COMPRESSION_SGILOG,
            Self::SgiLog24 => tags::COMPRESSION_SGILOG24,
            Self::Lzma => tags::COMPRESSION_LZMA,
            Self::Lerc => tags::COMPRESSION_LERC,
            Self::Jbig => tags::COMPRESSION_JBIG,
            Self::Zstd => tags::COMPRESSION_ZSTD,
            Self::Webp => tags::COMPRESSION_WEBP,
            Self::Custom(v) => v,
        }
    }
}

impl From<u16> for Compression {
    fn from(value: u16) -> Self {
        Self::from_u16(value)
    }
}

impl From<Compression> for u16 {
    fn from(value: Compression) -> Self {
        value.as_u16()
    }
}

/// Photometric color model (`TIFFTAG_PHOTOMETRIC`, tag 262).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Photometric {
    /// Minimum sample value is white (`PHOTOMETRIC_MINISWHITE`, 0).
    MinIsWhite,
    /// Minimum sample value is black (`PHOTOMETRIC_MINISBLACK`, 1).
    #[default]
    MinIsBlack,
    /// RGB color (`PHOTOMETRIC_RGB`, 2).
    Rgb,
    /// Indexed color palette (`PHOTOMETRIC_PALETTE`, 3).
    Palette,
    /// Transparency holdout mask (`PHOTOMETRIC_MASK`, 4).
    Mask,
    /// Color separations such as CMYK (`PHOTOMETRIC_SEPARATED`, 5).
    Separated,
    /// CCIR 601 YCbCr (`PHOTOMETRIC_YCBCR`, 6).
    YCbCr,
    /// 1976 CIE L*a*b* (`PHOTOMETRIC_CIELAB`, 8).
    CieLab,
    /// ICC L*a*b* (`PHOTOMETRIC_ICCLAB`, 9).
    IccLab,
    /// ITU L*a*b* (`PHOTOMETRIC_ITULAB`, 10).
    ItuLab,
    /// SGI CIE Log2(L) (`PHOTOMETRIC_LOGL`, 32844).
    LogL,
    /// SGI CIE Log2(L) (u', v') (`PHOTOMETRIC_LOGLUV`, 32845).
    LogLuv,
    /// Any other numeric photometric interpretation code.
    Custom(u16),
}

impl Photometric {
    /// Converts a raw 16-bit TIFF photometric code into [`Photometric`].
    #[must_use]
    pub const fn from_u16(value: u16) -> Self {
        match value {
            tags::PHOTOMETRIC_MINISWHITE => Self::MinIsWhite,
            tags::PHOTOMETRIC_MINISBLACK => Self::MinIsBlack,
            tags::PHOTOMETRIC_RGB => Self::Rgb,
            tags::PHOTOMETRIC_PALETTE => Self::Palette,
            tags::PHOTOMETRIC_MASK => Self::Mask,
            tags::PHOTOMETRIC_SEPARATED => Self::Separated,
            tags::PHOTOMETRIC_YCBCR => Self::YCbCr,
            tags::PHOTOMETRIC_CIELAB => Self::CieLab,
            tags::PHOTOMETRIC_ICCLAB => Self::IccLab,
            tags::PHOTOMETRIC_ITULAB => Self::ItuLab,
            tags::PHOTOMETRIC_LOGL => Self::LogL,
            tags::PHOTOMETRIC_LOGLUV => Self::LogLuv,
            other => Self::Custom(other),
        }
    }

    /// Returns the raw 16-bit TIFF photometric code.
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        match self {
            Self::MinIsWhite => tags::PHOTOMETRIC_MINISWHITE,
            Self::MinIsBlack => tags::PHOTOMETRIC_MINISBLACK,
            Self::Rgb => tags::PHOTOMETRIC_RGB,
            Self::Palette => tags::PHOTOMETRIC_PALETTE,
            Self::Mask => tags::PHOTOMETRIC_MASK,
            Self::Separated => tags::PHOTOMETRIC_SEPARATED,
            Self::YCbCr => tags::PHOTOMETRIC_YCBCR,
            Self::CieLab => tags::PHOTOMETRIC_CIELAB,
            Self::IccLab => tags::PHOTOMETRIC_ICCLAB,
            Self::ItuLab => tags::PHOTOMETRIC_ITULAB,
            Self::LogL => tags::PHOTOMETRIC_LOGL,
            Self::LogLuv => tags::PHOTOMETRIC_LOGLUV,
            Self::Custom(v) => v,
        }
    }
}

impl From<u16> for Photometric {
    fn from(value: u16) -> Self {
        Self::from_u16(value)
    }
}

impl From<Photometric> for u16 {
    fn from(value: Photometric) -> Self {
        value.as_u16()
    }
}

/// Planar sample storage configuration (`TIFFTAG_PLANARCONFIG`, tag 284).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PlanarConfig {
    /// Interleaved pixel samples in a single plane (`PLANARCONFIG_CONTIG`, 1).
    #[default]
    Contig,
    /// Separate planes per color component (`PLANARCONFIG_SEPARATE`, 2).
    Separate,
    /// Any other numeric planar configuration value.
    Unknown(u16),
}

impl PlanarConfig {
    /// Converts a raw `PlanarConfiguration` tag value into [`PlanarConfig`].
    #[must_use]
    pub const fn from_u16(value: u16) -> Self {
        match value {
            tags::PLANARCONFIG_CONTIG => Self::Contig,
            tags::PLANARCONFIG_SEPARATE => Self::Separate,
            other => Self::Unknown(other),
        }
    }

    /// Returns the raw 16-bit TIFF planar configuration code.
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        match self {
            Self::Contig => tags::PLANARCONFIG_CONTIG,
            Self::Separate => tags::PLANARCONFIG_SEPARATE,
            Self::Unknown(v) => v,
        }
    }
}

impl From<u16> for PlanarConfig {
    fn from(value: u16) -> Self {
        Self::from_u16(value)
    }
}

impl From<PlanarConfig> for u16 {
    fn from(value: PlanarConfig) -> Self {
        value.as_u16()
    }
}

/// Compression predictor scheme (`TIFFTAG_PREDICTOR`, tag 317).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Predictor {
    /// No prediction scheme (`PREDICTOR_NONE`, 1).
    #[default]
    None,
    /// Horizontal integer differencing (`PREDICTOR_HORIZONTAL`, 2).
    Horizontal,
    /// Floating-point byte shuffling predictor (`PREDICTOR_FLOATINGPOINT`, 3).
    FloatingPoint,
    /// Any other numeric predictor code (such as DNG predictors `34892..=34894`).
    Unknown(u16),
}

impl Predictor {
    /// Converts a raw `Predictor` tag value into [`Predictor`].
    #[must_use]
    pub const fn from_u16(value: u16) -> Self {
        match value {
            tags::PREDICTOR_NONE => Self::None,
            tags::PREDICTOR_HORIZONTAL => Self::Horizontal,
            tags::PREDICTOR_FLOATINGPOINT => Self::FloatingPoint,
            other => Self::Unknown(other),
        }
    }

    /// Returns the raw 16-bit TIFF predictor code.
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        match self {
            Self::None => tags::PREDICTOR_NONE,
            Self::Horizontal => tags::PREDICTOR_HORIZONTAL,
            Self::FloatingPoint => tags::PREDICTOR_FLOATINGPOINT,
            Self::Unknown(v) => v,
        }
    }
}

impl From<u16> for Predictor {
    fn from(value: u16) -> Self {
        Self::from_u16(value)
    }
}

impl From<Predictor> for u16 {
    fn from(value: Predictor) -> Self {
        value.as_u16()
    }
}

/// Numeric sample representation (`TIFFTAG_SAMPLEFORMAT`, tag 339).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SampleFormat {
    /// Unsigned integer (`SAMPLEFORMAT_UINT`, 1).
    #[default]
    Uint,
    /// Two's-complement signed integer (`SAMPLEFORMAT_INT`, 2).
    Int,
    /// IEEE-754 floating point (`SAMPLEFORMAT_IEEEFP`, 3).
    IeeeFp,
    /// Untyped sample data (`SAMPLEFORMAT_VOID`, 4).
    Void,
    /// Complex signed integer (`SAMPLEFORMAT_COMPLEXINT`, 5).
    ComplexInt,
    /// Complex IEEE floating point (`SAMPLEFORMAT_COMPLEXIEEEFP`, 6).
    ComplexFp,
    /// Any other numeric sample format code.
    Custom(u16),
}

impl SampleFormat {
    /// Converts a raw 16-bit `SampleFormat` tag value into [`SampleFormat`].
    #[must_use]
    pub const fn from_u16(value: u16) -> Self {
        match value {
            tags::SAMPLEFORMAT_UINT => Self::Uint,
            tags::SAMPLEFORMAT_INT => Self::Int,
            tags::SAMPLEFORMAT_IEEEFP => Self::IeeeFp,
            tags::SAMPLEFORMAT_VOID => Self::Void,
            tags::SAMPLEFORMAT_COMPLEXINT => Self::ComplexInt,
            tags::SAMPLEFORMAT_COMPLEXIEEEFP => Self::ComplexFp,
            other => Self::Custom(other),
        }
    }

    /// Returns the raw 16-bit TIFF sample format code.
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        match self {
            Self::Uint => tags::SAMPLEFORMAT_UINT,
            Self::Int => tags::SAMPLEFORMAT_INT,
            Self::IeeeFp => tags::SAMPLEFORMAT_IEEEFP,
            Self::Void => tags::SAMPLEFORMAT_VOID,
            Self::ComplexInt => tags::SAMPLEFORMAT_COMPLEXINT,
            Self::ComplexFp => tags::SAMPLEFORMAT_COMPLEXIEEEFP,
            Self::Custom(v) => v,
        }
    }
}

impl From<u16> for SampleFormat {
    fn from(value: u16) -> Self {
        Self::from_u16(value)
    }
}

impl From<SampleFormat> for u16 {
    fn from(value: SampleFormat) -> Self {
        value.as_u16()
    }
}

/// TIFF container format version (`42` Classic vs `43` BigTIFF).
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TiffFormat {
    /// Classic 32-bit offset TIFF (`42`).
    #[default]
    Classic = tags::TIFF_VERSION_CLASSIC,
    /// BigTIFF 64-bit offset TIFF (`43`).
    BigTiff = tags::TIFF_VERSION_BIG,
}

impl TiffFormat {
    /// Converts a raw TIFF version number (`42` or `43`) into [`TiffFormat`].
    #[must_use]
    pub const fn from_u16(value: u16) -> Option<Self> {
        match value {
            tags::TIFF_VERSION_CLASSIC => Some(Self::Classic),
            tags::TIFF_VERSION_BIG => Some(Self::BigTiff),
            _ => None,
        }
    }

    /// Returns the raw 16-bit TIFF version number (`42` or `43`).
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self as u16
    }
}

impl TryFrom<u16> for TiffFormat {
    type Error = TiffError;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        Self::from_u16(value).ok_or_else(|| {
            TiffError::InvalidHeader(format!("Unsupported TIFF format version {value}"))
        })
    }
}

impl From<TiffFormat> for u16 {
    fn from(value: TiffFormat) -> Self {
        value.as_u16()
    }
}

/// Builder configuring memory caps, bomb protection, strile loading, and codec registry when
/// opening or creating a TIFF stream.
#[derive(Clone)]
pub struct TiffOpenConfig {
    open_options: OpenOptions,
    max_compression_ratio: u64,
    strip_chop: bool,
    lazy_striles: bool,
    defer_striles: bool,
    stop_on_error: bool,
    endian: Option<Endian>,
    format: Option<TiffFormat>,
    codec_registry: CodecRegistry,
    diagnostics: Option<Arc<dyn DiagnosticHandler>>,
}

impl fmt::Debug for TiffOpenConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TiffOpenConfig")
            .field("open_options", &self.open_options)
            .field("max_compression_ratio", &self.max_compression_ratio)
            .field("strip_chop", &self.strip_chop)
            .field("lazy_striles", &self.lazy_striles)
            .field("defer_striles", &self.defer_striles)
            .field("stop_on_error", &self.stop_on_error)
            .field("endian", &self.endian)
            .field("format", &self.format)
            .field("codec_registry", &self.codec_registry)
            .finish()
    }
}

impl Default for TiffOpenConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl AsRef<TiffOpenConfig> for TiffOpenConfig {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl TiffOpenConfig {
    /// Creates a [`TiffOpenConfig`] with unlimited memory, strip chopping enabled, lazy striles
    /// disabled, `stop_on_error = true`, and the built-in [`CodecRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            open_options: OpenOptions::default(),
            max_compression_ratio: 0,
            strip_chop: true,
            lazy_striles: false,
            defer_striles: false,
            stop_on_error: true,
            endian: None,
            format: None,
            codec_registry: CodecRegistry::new(),
            diagnostics: None,
        }
    }

    /// Sets the maximum allowed single allocation size in bytes (`0` = unlimited).
    #[must_use]
    pub fn with_max_single_mem_alloc(mut self, bytes: usize) -> Self {
        self.open_options.max_single_mem_alloc = bytes;
        self
    }

    /// Sets the maximum allowed cumulated live allocation size in bytes (`0` = unlimited).
    #[must_use]
    pub fn with_max_cumulated_mem_alloc(mut self, bytes: usize) -> Self {
        self.open_options.max_cumulated_mem_alloc = bytes;
        self
    }

    /// Replaces the inner [`OpenOptions`] directly.
    #[must_use]
    pub fn with_open_options(mut self, options: OpenOptions) -> Self {
        self.open_options = options;
        self
    }

    /// Sets the maximum `decoded / compressed` expansion ratio (`0` = unlimited).
    #[must_use]
    pub fn with_max_compression_ratio(mut self, max_ratio: u64) -> Self {
        self.max_compression_ratio = max_ratio;
        self
    }

    /// Enables or disables warning diagnostics for unrecognized IFD tags.
    #[must_use]
    pub fn with_warn_about_unknown_tags(mut self, warn: bool) -> Self {
        self.open_options.warn_about_unknown_tags = warn;
        self
    }

    /// Enables or disables virtual strip chopping for single/large uncompressed strips (`'C'`/`'c'`).
    #[must_use]
    pub fn with_strip_chop(mut self, strip_chop: bool) -> Self {
        self.strip_chop = strip_chop;
        self
    }

    /// Enables or disables lazy on-demand strile offset/bytecount loading (`'O'` when reading).
    #[must_use]
    pub fn with_lazy_striles(mut self, lazy_striles: bool) -> Self {
        self.lazy_striles = lazy_striles;
        self
    }

    /// Enables or disables deferred strile array loading/writing (`'D'`).
    #[must_use]
    pub fn with_defer_striles(mut self, defer_striles: bool) -> Self {
        self.defer_striles = defer_striles;
        self
    }

    /// Sets default RGBA `stop_on_error` behavior for readers opened with this configuration.
    #[must_use]
    pub fn with_stop_on_error(mut self, stop: bool) -> Self {
        self.stop_on_error = stop;
        self
    }

    /// Sets explicit stream byte order (`'l'` or `'b'`) for newly created files.
    #[must_use]
    pub fn with_endian(mut self, endian: Endian) -> Self {
        self.endian = Some(endian);
        self
    }

    /// Sets explicit container format ([`TiffFormat::Classic`] or [`TiffFormat::BigTiff`]).
    #[must_use]
    pub fn with_format(mut self, format: TiffFormat) -> Self {
        self.format = Some(format);
        self
    }

    /// Uses a custom [`CodecRegistry`] instead of the default built-in registry.
    #[must_use]
    pub fn with_codec_registry(mut self, registry: CodecRegistry) -> Self {
        self.codec_registry = registry;
        self
    }

    /// Installs a [`DiagnosticHandler`] for capturing library errors and warnings.
    #[must_use]
    pub fn with_diagnostics(mut self, handler: Arc<dyn DiagnosticHandler>) -> Self {
        self.diagnostics = Some(handler);
        self
    }

    /// Returns the configured [`OpenOptions`].
    #[must_use]
    pub const fn open_options(&self) -> &OpenOptions {
        &self.open_options
    }

    /// Returns the configured compression-bomb ratio limit (`0` = unlimited).
    #[must_use]
    pub const fn max_compression_ratio(&self) -> u64 {
        self.max_compression_ratio
    }

    /// Returns whether virtual strip chopping is enabled on read.
    #[must_use]
    pub const fn strip_chop(&self) -> bool {
        self.strip_chop
    }

    /// Returns whether lazy strile lookup (`'O'`) is enabled on read.
    #[must_use]
    pub const fn lazy_striles(&self) -> bool {
        self.lazy_striles
    }

    /// Returns whether deferred strile loading (`'D'`) is enabled.
    #[must_use]
    pub const fn defer_striles(&self) -> bool {
        self.defer_striles
    }

    /// Returns whether RGBA decoding stops on the first corrupt chunk.
    #[must_use]
    pub const fn stop_on_error(&self) -> bool {
        self.stop_on_error
    }

    /// Returns the configured byte-order override, if any.
    #[must_use]
    pub const fn endian(&self) -> Option<Endian> {
        self.endian
    }

    /// Returns the configured format override, if any.
    #[must_use]
    pub const fn format(&self) -> Option<TiffFormat> {
        self.format
    }

    /// Returns the active [`CodecRegistry`].
    #[must_use]
    pub const fn codec_registry(&self) -> &CodecRegistry {
        &self.codec_registry
    }

    /// Builds a canonical LibTIFF mode string for the given base access (`"r"`, `"r+"`, `"w"`, `"a"`).
    ///
    /// Note on `'O'` (`lazy_striles`) vs `'D'` (`defer_striles`):
    /// - For read-only `"r"`, `'O'` already implies deferred strile array loading (`defer_strile_load`)
    ///   in `OpenMode::parse`, so when both `lazy_striles` and `defer_striles` are set, `'O'`
    ///   supersedes `'D'`.
    /// - For writable modes (`"r+"`, `"w"`, `"a"`), `'O'` does not apply (`lazy_striles` is ignored)
    ///   and `'D'` enables deferred strile placeholder writing when `defer_striles` is set.
    #[must_use]
    pub fn mode_string(&self, base_access: &str) -> String {
        let mut mode = String::from(base_access);
        if let Some(endian) = self.endian {
            mode.push(match endian {
                Endian::Little => 'l',
                Endian::Big => 'b',
            });
        }
        if let Some(fmt) = self.format {
            mode.push(match fmt {
                TiffFormat::Classic => '4',
                TiffFormat::BigTiff => '8',
            });
        }
        if base_access == "r" {
            if !self.strip_chop {
                mode.push('c');
            }
            if self.lazy_striles {
                // `'O'` already implies deferred strile loading (`'D'`).
                mode.push('O');
            } else if self.defer_striles {
                mode.push('D');
            }
        } else if self.defer_striles {
            mode.push('D');
        }
        mode
    }
}

pub(crate) fn open_pipeline(
    io: Box<dyn TiffIo>,
    name: &str,
    mode: &str,
    config: &TiffOpenConfig,
) -> TiffResult<TiffPipeline> {
    let diag: Arc<dyn DiagnosticHandler> = config
        .diagnostics
        .clone()
        .unwrap_or_else(|| Arc::new(NoopDiagnosticHandler));
    let factory = config.codec_registry.as_factory();
    let mut doc = TiffDocument::open_with_extensions(
        io,
        mode,
        config.open_options.clone(),
        diag,
        Some(factory),
    )?;
    if !name.is_empty() {
        doc.set_file_name(name);
    }
    let mut pipe = TiffPipeline::from_document(doc, config.codec_registry.clone());
    if config.max_compression_ratio > 0 {
        let max_decoded = pipe.bomb_guard().max_decoded_bytes;
        pipe.set_bomb_guard(CompressionBombGuard::new(
            config.max_compression_ratio,
            max_decoded,
        ));
    }
    Ok(pipe)
}

pub(crate) fn checked_usize(val: u64, module: &str) -> TiffResult<usize> {
    if val > isize::MAX as u64 {
        return Err(TiffError::integer_overflow(module.to_owned()));
    }
    Ok(val as usize)
}

pub(crate) struct TrackedBuf<T> {
    pub buf: Vec<T>,
    pub tracked: usize,
}

impl<T: Default + Clone> TrackedBuf<T> {
    pub(crate) fn alloc_zeroed(
        tracker: &mut AllocTracker,
        len: usize,
        module: &str,
    ) -> TiffResult<Self> {
        let mut buf = Vec::new();
        let tracked = tracker.try_reserve_vec(&mut buf, len, module)?;
        buf.resize(len, T::default());
        Ok(Self { buf, tracked })
    }

    pub(crate) fn release(self, tracker: &mut AllocTracker) {
        tracker.record_free(self.tracked);
    }

    pub(crate) fn into_vec(self, tracker: &mut AllocTracker) -> Vec<T> {
        tracker.record_free(self.tracked);
        self.buf
    }
}

pub(crate) fn with_tracked_buf<T: Default + Clone, R>(
    pipe: &mut TiffPipeline,
    len: usize,
    module: &str,
    f: impl FnOnce(&mut TiffPipeline, &mut [T]) -> TiffResult<R>,
) -> TiffResult<(Vec<T>, R)> {
    let mut tb = TrackedBuf::<T>::alloc_zeroed(pipe.tracker_mut(), len, module)?;
    let res = f(pipe, &mut tb.buf);
    match res {
        Ok(val) => Ok((tb.into_vec(pipe.tracker_mut()), val)),
        Err(err) => {
            tb.release(pipe.tracker_mut());
            Err(err)
        }
    }
}

pub(crate) fn with_tracked_scratch<T: Default + Clone, R>(
    pipe: &mut TiffPipeline,
    len: usize,
    module: &str,
    f: impl FnOnce(&mut TiffPipeline, &mut [T]) -> TiffResult<R>,
) -> TiffResult<R> {
    with_tracked_buf(pipe, len, module, f).map(|(_, val)| val)
}

/// Decoded RGBA image buffer storing packed ABGR `u32` pixels (matching LibTIFF `rgba_pack`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaBuffer {
    /// Image or region buffer width in pixels.
    pub width: u32,
    /// Image or region buffer height in pixels.
    pub height: u32,
    /// Valid decoded pixel width (`<= width`, trimmed on partial edge tiles).
    pub valid_width: u32,
    /// Valid decoded pixel height (`<= height`, trimmed on partial edge strips/tiles).
    pub valid_height: u32,
    /// Pixel orientation of `pixels` (e.g., [`Orientation::TopLeft`]).
    pub orientation: Orientation,
    /// `true` when decoding completed without non-fatal chunk errors (`stop_on_error = false`).
    pub clean: bool,
    /// Packed ABGR `u32` pixels (`r | (g << 8) | (b << 16) | (a << 24)`).
    pub pixels: Vec<u32>,
}

impl Default for RgbaBuffer {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            valid_width: 0,
            valid_height: 0,
            orientation: Orientation::TopLeft,
            clean: true,
            pixels: Vec::new(),
        }
    }
}

impl RgbaBuffer {
    /// Converts packed ABGR `u32` pixels into `[R, G, B, A]` byte order safely without `unsafe`.
    #[must_use]
    pub fn to_rgba8(&self) -> Vec<u8> {
        self.pixels.iter().flat_map(|p| p.to_le_bytes()).collect()
    }
}
