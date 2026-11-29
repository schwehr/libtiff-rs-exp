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

//! TIFF RGBA image decoding pipeline (`TIFFRGBAImage` equivalent).
//!
//! # Examples
//!
//! Stateful decoding with [`RgbaImage::begin`], [`RgbaImage::get`], and [`RgbaImage::end`]:
//!
//! ```
//! use tiff_codecs::TiffPipeline;
//! use tiff_core::tags;
//! use tiff_io::MemoryIo;
//! use tiff_rgba::{
//!     rgba_get_a, rgba_get_b, rgba_get_g, rgba_get_r, Orientation, RgbaImage,
//! };
//!
//! # // Minimal valid 1x1 uncompressed 8-bit RGB TIFF (little-endian, strip at offset 8).
//! # let tiff_bytes: Vec<u8> = vec![
//! #     0x49, 0x49, 0x2a, 0x00, 0x0c, 0x00, 0x00, 0x00, // II, 42, IFD at 12
//! #     0x10, 0x20, 0x30, 0x00, // RGB pixel (16, 32, 48) at offset 8 + pad
//! #     0x09, 0x00, // 9 IFD entries at offset 12
//! #     0x00, 0x01, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, // ImageWidth = 1
//! #     0x01, 0x01, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, // ImageLength = 1
//! #     0x02, 0x01, 0x03, 0x00, 0x03, 0x00, 0x00, 0x00, 0x7e, 0x00, 0x00, 0x00, // BitsPerSample -> off 126
//! #     0x03, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, // Compression = 1
//! #     0x06, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, // Photometric = 2 (RGB)
//! #     0x11, 0x01, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, // StripOffsets = 8
//! #     0x15, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, // SamplesPerPixel = 3
//! #     0x16, 0x01, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, // RowsPerStrip = 1
//! #     0x17, 0x01, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, // StripByteCounts = 3
//! #     0x00, 0x00, 0x00, 0x00, // Next IFD = 0 (offset 122)
//! #     0x08, 0x00, 0x08, 0x00, 0x08, 0x00, // BitsPerSample = [8, 8, 8] (offset 126)
//! # ];
//! let mut pipe = TiffPipeline::open(Box::new(MemoryIo::read_only(tiff_bytes, "rgb.tif")), "r")?;
//! let mut img = RgbaImage::begin(&mut pipe, true)?;
//! img.set_req_orientation(Orientation::TopLeft);
//! let mut raster = vec![0u32; (img.meta().width * img.meta().height) as usize];
//! let ok = img.get(&mut pipe, &mut raster, img.meta().width, img.meta().height)?;
//! assert!(ok && !img.had_nonfatal_error());
//! assert_eq!((rgba_get_r(raster[0]), rgba_get_g(raster[0]), rgba_get_b(raster[0]), rgba_get_a(raster[0])), (16, 32, 48, 255));
//! img.end(&mut pipe);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! One-shot validation and decoding with [`rgba_image_ok`] and [`read_rgba_image_oriented`]:
//!
//! ```
//! use tiff_codecs::TiffPipeline;
//! use tiff_io::MemoryIo;
//! use tiff_rgba::{read_rgba_image_oriented, rgba_image_ok, rgba_pack, Orientation};
//!
//! # let tiff_bytes: Vec<u8> = vec![
//! #     0x49, 0x49, 0x2a, 0x00, 0x0c, 0x00, 0x00, 0x00,
//! #     0x10, 0x20, 0x30, 0x00,
//! #     0x09, 0x00,
//! #     0x00, 0x01, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
//! #     0x01, 0x01, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
//! #     0x02, 0x01, 0x03, 0x00, 0x03, 0x00, 0x00, 0x00, 0x7e, 0x00, 0x00, 0x00,
//! #     0x03, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
//! #     0x06, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
//! #     0x11, 0x01, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00,
//! #     0x15, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
//! #     0x16, 0x01, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
//! #     0x17, 0x01, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
//! #     0x00, 0x00, 0x00, 0x00,
//! #     0x08, 0x00, 0x08, 0x00, 0x08, 0x00,
//! # ];
//! let mut pipe = TiffPipeline::open(Box::new(MemoryIo::read_only(tiff_bytes, "rgb.tif")), "r")?;
//! rgba_image_ok(&pipe).map_err(|e| format!("unsupported: {e}"))?;
//! let mut raster = vec![0u32; 1];
//! read_rgba_image_oriented(&mut pipe, 1, 1, &mut raster, Orientation::BotLeft, true)?;
//! assert_eq!(raster[0], rgba_pack(16, 32, 48, 255));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

pub mod engine;
pub mod put_contig;
pub mod put_separate;
pub mod types;
pub mod validate;

#[cfg(test)]
mod diff_tests;
#[cfg(test)]
mod lib_tests;

pub use engine::{
    read_rgba_image, read_rgba_image_oriented, read_rgba_strip, read_rgba_strip_ext,
    read_rgba_strip_oriented, read_rgba_tile, read_rgba_tile_ext, read_rgba_tile_oriented,
    RgbaImage,
};
pub use put_contig::put_contig_default;
pub use put_separate::put_separate_default;
pub use types::{
    build_bitdepth_16_to_8_lut, build_bw_maps, build_palette_maps, build_ua_to_aa_lut, orient_flip,
    rgba_get_a, rgba_get_b, rgba_get_g, rgba_get_r, rgba_pack, tiff_pack, AlphaKind,
    CustomPutHook, DefaultAbgrPut, OrientFlip, Orientation, PutContext, PutHookSource, PutRect,
    RgbaDecodeMode, RgbaImageMeta, RgbaLuts, RgbaPutSink, SeparatePlanes, FLIP_HORIZONTALLY,
    FLIP_VERTICALLY,
};
pub use validate::{rgba_image_ok, rgba_image_ok_with_mode};

/// Smoke check confirming linkage with `tiff-codecs`.
pub fn rgba_version() -> &'static str {
    tiff_codecs::codecs_version()
}
