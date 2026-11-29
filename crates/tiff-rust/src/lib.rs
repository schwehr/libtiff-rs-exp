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

#![forbid(unsafe_code)]

//! Idiomatic safe Rust interface to `libtiff-rs`.
//!
//! This crate provides [`TiffReader`] / [`TiffDecoder`] and [`TiffWriter`] / [`TiffEncoder`]
//! with strongly-typed enums, memory-bounded [`TiffOpenConfig`], RGBA decoding via [`RgbaBuffer`],
//! and GeoTIFF/GDAL metadata helpers ([`GeoTiffTags`], [`DirectoryInfo`]).
//!
//! # Examples
//!
//! ## In-memory RGB roundtrip and RGBA decoding
//!
//! ```rust
//! use tiff_rust::{
//!     rgba_get_b, rgba_get_g, rgba_get_r, Compression, Orientation, Photometric, TiffReader,
//!     TiffWriter,
//! };
//!
//! let mut writer = TiffWriter::to_memory()?;
//! writer
//!     .configure_image(2, 2, 8, 3)?
//!     .set_photometric(Photometric::Rgb)?
//!     .set_compression(Compression::Lzw)?
//!     .set_rows_per_strip(2)?;
//! let rgb: Vec<u8> = vec![
//!     255, 0, 0,   0, 255, 0,
//!     0, 0, 255,   255, 255, 255,
//! ];
//! writer.write_image_bytes(&rgb)?;
//! let bytes = writer.finish_into_bytes()?;
//!
//! let mut reader = TiffReader::from_vec(bytes)?;
//! assert_eq!(reader.width()?, 2);
//! assert_eq!(reader.height()?, 2);
//! assert_eq!(reader.compression(), Compression::Lzw);
//! assert_eq!(reader.read_image_bytes()?, rgb);
//!
//! reader.rgba_ok()?;
//! let rgba = reader.read_rgba()?;
//! assert_eq!(rgba_get_r(rgba.pixels[0]), 255);
//! assert_eq!(rgba_get_g(rgba.pixels[1]), 255);
//! assert_eq!(rgba_get_b(rgba.pixels[2]), 255);
//! assert_eq!(rgba.to_rgba8().len(), 16);
//! assert_eq!(rgba.orientation, Orientation::TopLeft);
//! assert!(rgba.clean);
//!
//! let bot_left = reader.read_rgba_oriented(Orientation::BotLeft)?;
//! assert_eq!(rgba_get_b(bot_left.pixels[0]), 255);
//! # Ok::<(), tiff_rust::TiffError>(())
//! ```
//!
//! ## Writing and extracting GeoTIFF / GDAL metadata
//!
//! ```rust
//! use tiff_rust::{Compression, GeoTiffTags, TiffReader, TiffWriter};
//!
//! let geo = GeoTiffTags::new()
//!     .with_pixel_scale([10.0, 10.0, 0.0])
//!     .with_tiepoints([0.0, 0.0, 0.0, 500_000.0, 4_500_000.0, 0.0])
//!     .with_geo_key_directory([1, 1, 0, 1, 1024, 0, 1, 1])
//!     .with_geo_ascii_params("WGS 84|")
//!     .with_gdal_nodata("-9999");
//!
//! let mut writer = TiffWriter::to_memory()?;
//! writer
//!     .configure_image(4, 4, 8, 1)?
//!     .set_compression(Compression::AdobeDeflate)?
//!     .set_geotiff_tags(&geo)?;
//! writer.write_image_bytes(&vec![42u8; 16])?;
//! let tiff_bytes = writer.finish_into_bytes()?;
//!
//! let reader = TiffReader::from_vec(tiff_bytes)?;
//! let parsed = reader.geotiff_tags();
//! assert_eq!(parsed.pixel_scale(), Some(&[10.0, 10.0, 0.0][..]));
//! assert_eq!(
//!     parsed.geo_transform(),
//!     Some([500_000.0, 10.0, 0.0, 4_500_000.0, 0.0, -10.0])
//! );
//! assert_eq!(parsed.geo_keys().count(), 1);
//! assert_eq!(parsed.gdal_nodata(), Some("-9999"));
//! assert_eq!(parsed.geo_ascii_params(), Some("WGS 84|"));
//! # Ok::<(), tiff_rust::TiffError>(())
//! ```

pub mod metadata;
pub mod reader;
pub mod types;
pub mod writer;

#[cfg(test)]
#[path = "lib_tests.rs"]
mod lib_tests;

pub use metadata::{DirectoryInfo, GeoKey, GeoTiffTags};
pub use reader::{TiffDecoder, TiffReader};
pub use types::{
    Compression, Photometric, PlanarConfig, Predictor, RgbaBuffer, SampleFormat, TiffFormat,
    TiffOpenConfig,
};
pub use writer::{TiffEncoder, TiffWriter};

pub use tiff_codecs::{CodecRegistry, CompressionBombGuard, TiffPipeline};
pub use tiff_core::alloc::{AllocTracker, OpenOptions};
pub use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
pub use tiff_core::tags::{self, TiffDataType};
pub use tiff_io::{
    CodecInfo, DiagnosticHandler, Endian, FdIo, FieldDescriptor, FieldInfo, FieldRegistry, FileIo,
    FnDiagnosticHandler, ImageGeometry, MemoryIo, NoopDiagnosticHandler, TagValue, TiffDocument,
    TiffHeader, TiffIo, VecDiagnosticHandler,
};
pub use tiff_rgba::{
    rgba_get_a, rgba_get_b, rgba_get_g, rgba_get_r, rgba_image_ok, rgba_image_ok_with_mode,
    rgba_pack, tiff_pack, AlphaKind, Orientation, RgbaDecodeMode, RgbaImage,
};

/// Smoke check confirming linkage with `tiff-rgba`.
pub fn rust_api_version() -> &'static str {
    tiff_rgba::rgba_version()
}
