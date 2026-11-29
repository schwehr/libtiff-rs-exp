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

//! Core types, LUT builders, pixel packing helpers, and put-hook traits.

use tiff_core::color::{CieLabToRgb, YCbCrToRgb};
use tiff_core::error::TiffResult;
use tiff_core::tags;

/// Vertical flip bit in orientation flip flags (matching LibTIFF `FLIP_VERTICALLY`).
pub const FLIP_VERTICALLY: u8 = 0x01;

/// Horizontal flip bit in orientation flip flags (matching LibTIFF `FLIP_HORIZONTALLY`).
pub const FLIP_HORIZONTALLY: u8 = 0x02;

/// TIFF image orientation (`TIFFTAG_ORIENTATION`, values `1..=8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u16)]
pub enum Orientation {
    /// Row 0 is visual top, column 0 is visual left (`1`).
    #[default]
    TopLeft = tags::ORIENTATION_TOPLEFT,
    /// Row 0 is visual top, column 0 is visual right (`2`).
    TopRight = tags::ORIENTATION_TOPRIGHT,
    /// Row 0 is visual bottom, column 0 is visual right (`3`).
    BotRight = tags::ORIENTATION_BOTRIGHT,
    /// Row 0 is visual bottom, column 0 is visual left (`4`).
    BotLeft = tags::ORIENTATION_BOTLEFT,
    /// Row 0 is visual left, column 0 is visual top (`5`).
    LeftTop = tags::ORIENTATION_LEFTTOP,
    /// Row 0 is visual right, column 0 is visual top (`6`).
    RightTop = tags::ORIENTATION_RIGHTTOP,
    /// Row 0 is visual right, column 0 is visual bottom (`7`).
    RightBot = tags::ORIENTATION_RIGHTBOT,
    /// Row 0 is visual left, column 0 is visual bottom (`8`).
    LeftBot = tags::ORIENTATION_LEFTBOT,
}

impl Orientation {
    /// Converts a raw TIFF orientation tag value (`1..=8`) to [`Orientation`].
    #[must_use]
    pub const fn from_u16(value: u16) -> Option<Self> {
        match value {
            tags::ORIENTATION_TOPLEFT => Some(Self::TopLeft),
            tags::ORIENTATION_TOPRIGHT => Some(Self::TopRight),
            tags::ORIENTATION_BOTRIGHT => Some(Self::BotRight),
            tags::ORIENTATION_BOTLEFT => Some(Self::BotLeft),
            tags::ORIENTATION_LEFTTOP => Some(Self::LeftTop),
            tags::ORIENTATION_RIGHTTOP => Some(Self::RightTop),
            tags::ORIENTATION_RIGHTBOT => Some(Self::RightBot),
            tags::ORIENTATION_LEFTBOT => Some(Self::LeftBot),
            _ => None,
        }
    }

    /// Returns the numeric TIFF orientation constant (`1..=8`).
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    /// Returns `true` for orientations whose X and Y axes are transposed (`5..=8`).
    #[must_use]
    pub const fn is_transposed(self) -> bool {
        matches!(
            self,
            Self::LeftTop | Self::RightTop | Self::RightBot | Self::LeftBot
        )
    }

    /// Returns `true` when origin vertical edge is bottom (`3, 4, 7, 8`), matching
    /// LibTIFF `setorientation()`.
    #[must_use]
    pub const fn is_bottom(self) -> bool {
        matches!(
            self,
            Self::BotRight | Self::BotLeft | Self::RightBot | Self::LeftBot
        )
    }

    /// Returns `true` when origin horizontal edge is right (`2, 3, 6, 7`), matching
    /// LibTIFF `setorientation()`.
    #[must_use]
    pub const fn is_right(self) -> bool {
        matches!(
            self,
            Self::TopRight | Self::BotRight | Self::RightTop | Self::RightBot
        )
    }

    /// Computes horizontal/vertical flip flags matching LibTIFF `setorientation()`.
    #[must_use]
    pub const fn flip_to(self, requested: Self) -> OrientFlip {
        orient_flip(self, requested)
    }
}

/// Orientation transform flags computed from file orientation vs requested orientation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OrientFlip {
    /// Mirror rows top-to-bottom (`FLIP_VERTICALLY`).
    pub flip_vertically: bool,
    /// Mirror pixels left-to-right (`FLIP_HORIZONTALLY`).
    pub flip_horizontally: bool,
}

impl OrientFlip {
    /// Converts flip flags to the LibTIFF bitmask (`FLIP_VERTICALLY | FLIP_HORIZONTALLY`).
    #[must_use]
    pub const fn bits(self) -> u8 {
        let mut bits = 0u8;
        if self.flip_vertically {
            bits |= FLIP_VERTICALLY;
        }
        if self.flip_horizontally {
            bits |= FLIP_HORIZONTALLY;
        }
        bits
    }
}

/// Computes flip flags matching LibTIFF `setorientation()` in `tif_getimage.c`.
#[must_use]
pub const fn orient_flip(file_orientation: Orientation, req_orientation: Orientation) -> OrientFlip {
    OrientFlip {
        flip_vertically: file_orientation.is_bottom() != req_orientation.is_bottom(),
        flip_horizontally: file_orientation.is_right() != req_orientation.is_right(),
    }
}

/// Alpha interpretation active on the decoded image (`TIFFRGBAImage.alpha`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u16)]
pub enum AlphaKind {
    /// No alpha channel (opaque `255`).
    #[default]
    None = tags::EXTRASAMPLE_UNSPECIFIED,
    /// Premultiplied / associated alpha (`EXTRASAMPLE_ASSOCALPHA`).
    Associated = tags::EXTRASAMPLE_ASSOCALPHA,
    /// Straight / unassociated alpha (`EXTRASAMPLE_UNASSALPHA`).
    Unassociated = tags::EXTRASAMPLE_UNASSALPHA,
}

impl AlphaKind {
    /// Converts an `EXTRASAMPLE_*` tag code to [`AlphaKind`].
    #[must_use]
    pub const fn from_extra_sample(code: u16) -> Self {
        match code {
            tags::EXTRASAMPLE_ASSOCALPHA => Self::Associated,
            tags::EXTRASAMPLE_UNASSALPHA => Self::Unassociated,
            _ => Self::None,
        }
    }

    /// Returns the LibTIFF integer code (`0`, `1`, or `2`).
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self as u16
    }
}

/// Controls validation strictness and extended format support.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RgbaDecodeMode {
    /// Strict parity with upstream LibTIFF 4.7.2 `TIFFRGBAImageOK` / `TIFFRGBAImageBegin`.
    #[default]
    LibTiff,
    /// Extends decoding to 32-bit int/float, 1/2/4-bit RGB, 16-bit palette/CMYK,
    /// separate subsampled YCbCr, and ICCLab/ITULab.
    Extended,
}

/// Packs 8-bit `(r, g, b, a)` channels into a LibTIFF packed ABGR `u32` pixel.
#[inline]
#[must_use]
pub const fn rgba_pack(r: u8, g: u8, b: u8, a: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16) | ((a as u32) << 24)
}

/// Alias for [`rgba_pack`] matching `TIFFPack`-style helpers.
#[inline]
#[must_use]
pub const fn tiff_pack(r: u8, g: u8, b: u8, a: u8) -> u32 {
    rgba_pack(r, g, b, a)
}

/// Extracts the red byte (`bits 0..8`) matching `TIFFGetR`.
#[inline]
#[must_use]
pub const fn rgba_get_r(abgr: u32) -> u8 {
    (abgr & 0xff) as u8
}

/// Extracts the green byte (`bits 8..16`) matching `TIFFGetG`.
#[inline]
#[must_use]
pub const fn rgba_get_g(abgr: u32) -> u8 {
    ((abgr >> 8) & 0xff) as u8
}

/// Extracts the blue byte (`bits 16..24`) matching `TIFFGetB`.
#[inline]
#[must_use]
pub const fn rgba_get_b(abgr: u32) -> u8 {
    ((abgr >> 16) & 0xff) as u8
}

/// Extracts the alpha byte (`bits 24..32`) matching `TIFFGetA`.
#[inline]
#[must_use]
pub const fn rgba_get_a(abgr: u32) -> u8 {
    ((abgr >> 24) & 0xff) as u8
}

/// Builds the 65536-byte `UaToAa` premultiplication lookup table matching `init_ua_to_aa`.
#[must_use]
pub fn build_ua_to_aa_lut() -> Vec<u8> {
    let mut lut = vec![0u8; 256 * 256];
    for alpha in 1usize..256 {
        let base = alpha * 256;
        for u in 0usize..256 {
            lut[base + u] = ((u * alpha + 127) / 255) as u8;
        }
    }
    lut
}

/// Builds the 65536-byte `Bitdepth16To8` lookup table matching `tif_getimage.c`.
#[must_use]
pub fn build_bitdepth_16_to_8_lut() -> Vec<u8> {
    let mut lut = vec![0u8; 65536];
    for (i, slot) in lut.iter_mut().enumerate() {
        *slot = ((i * 255 + 32767) / 65535) as u8;
    }
    lut
}

/// Builds grayscale `Map` (`1..=256` entries) and packed `BWmap` (`256 * (8/bps)` ABGR entries).
#[must_use]
pub fn build_bw_maps(bps: u16, photometric: u16) -> (Vec<u8>, Option<Vec<u32>>) {
    let n = 1usize << bps;
    let max_sample = n - 1;
    let mut map = vec![0u8; n];
    for (i, slot) in map.iter_mut().enumerate() {
        let scaled = ((i * 255) / max_sample) as u8;
        *slot = if photometric == tags::PHOTOMETRIC_MINISWHITE {
            255 - scaled
        } else {
            scaled
        };
    }
    let bw_map = if bps < 8 {
        let pixels_per_byte = 8usize / (bps as usize);
        let shift_init = 8 - (bps as usize);
        let mask = max_sample;
        let mut table = Vec::with_capacity(256 * pixels_per_byte);
        for byte in 0usize..256 {
            for k in 0..pixels_per_byte {
                let sample = (byte >> (shift_init - k * (bps as usize))) & mask;
                let g = map[sample];
                table.push(rgba_pack(g, g, g, 0xff));
            }
        }
        Some(table)
    } else {
        let mut table = Vec::with_capacity(256);
        for &g in &map {
            table.push(rgba_pack(g, g, g, 0xff));
        }
        Some(table)
    };
    (map, bw_map)
}

/// Converts 16-bit palette channels to 8-bit (`val >> 8`, matching `cvtColorMap`)
/// and constructs `PALmap` for packed `1/2/4/8`-bit palette images.
#[must_use]
pub fn build_palette_maps(
    bps: u16,
    red: &[u16],
    green: &[u16],
    blue: &[u16],
) -> (Vec<u8>, Vec<u8>, Vec<u8>, Option<Vec<u32>>) {
    let r8: Vec<u8> = red.iter().map(|&v| (v >> 8) as u8).collect();
    let g8: Vec<u8> = green.iter().map(|&v| (v >> 8) as u8).collect();
    let b8: Vec<u8> = blue.iter().map(|&v| (v >> 8) as u8).collect();
    let pal_map = if bps <= 8 {
        let pixels_per_byte = 8usize / (bps as usize);
        let shift_init = 8 - (bps as usize);
        let mask = (1usize << bps) - 1;
        let mut table = Vec::with_capacity(256 * pixels_per_byte);
        for byte in 0usize..256 {
            for k in 0..pixels_per_byte {
                let idx = (byte >> (shift_init - k * (bps as usize))) & mask;
                let pixel = rgba_pack(r8[idx], g8[idx], b8[idx], 0xff);
                table.push(pixel);
            }
        }
        Some(table)
    } else {
        None
    };
    (r8, g8, b8, pal_map)
}

/// Public metadata describing an active [`crate::RgbaImage`] configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RgbaImageMeta {
    /// TIFF image width in pixels.
    pub width: u32,
    /// TIFF image height in pixels.
    pub height: u32,
    /// Effective bits per sample used while decoding pixels.
    pub bitspersample: u16,
    /// Effective samples per pixel used while decoding pixels.
    pub samplesperpixel: u16,
    /// Sample format (`SAMPLEFORMAT_*`).
    pub sampleformat: u16,
    /// Photometric interpretation (`PHOTOMETRIC_*`).
    pub photometric: u16,
    /// Compression scheme (`COMPRESSION_*`).
    pub compression: u16,
    /// Planar configuration (`PLANARCONFIG_*`).
    pub planarconfig: u16,
    /// Source orientation from `TIFFTAG_ORIENTATION`.
    pub orientation: Orientation,
    /// Destination orientation requested by the caller (default `BotLeft`).
    pub req_orientation: Orientation,
    /// Alpha handling mode (`None`, `Associated`, or `Unassociated`).
    pub alpha: AlphaKind,
    /// `true` when decoded data is chunky (`PLANARCONFIG_CONTIG` or single-plane).
    pub is_contig: bool,
    /// Whether decoding aborts on the first corrupt strip or tile.
    pub stop_on_error: bool,
    /// Validation/decoding mode (`LibTiff` or `Extended`).
    pub mode: RgbaDecodeMode,
    /// Starting row offset for subwindow, strip, or tile reads.
    pub row_offset: i32,
    /// Starting column offset for subwindow or tile reads.
    pub col_offset: i32,
    /// YCbCr chroma subsampling factors `[horiz, vert]`.
    pub ycbcr_subsampling: [u16; 2],
    /// CMYK `DotRange` `[min, max]` tag values.
    pub dot_range: [u16; 2],
}

/// Lookup tables and color-space converters held by `RgbaImage`.
#[derive(Debug, Clone, Default)]
pub struct RgbaLuts {
    /// Grayscale 8-bit intensity ramp (`Map` in `TIFFRGBAImage`).
    pub map: Option<Vec<u8>>,
    /// Packed ABGR lookup table for `1/2/4/8`-bit grayscale (`BWmap`).
    pub bw_map: Option<Vec<u32>>,
    /// Packed ABGR lookup table for `1/2/4/8`-bit palette (`PALmap`).
    pub pal_map: Option<Vec<u32>>,
    /// Scaled 8-bit red palette channel (`redcmap`).
    pub red_cmap: Option<Vec<u8>>,
    /// Scaled 8-bit green palette channel (`greencmap`).
    pub green_cmap: Option<Vec<u8>>,
    /// Scaled 8-bit blue palette channel (`bluecmap`).
    pub blue_cmap: Option<Vec<u8>>,
    /// 16-bit palette `[r, g, b]` tables for extended 16-bit palette decoding.
    pub cmap16: Option<[Vec<u16>; 3]>,
    /// Unassociated-to-associated alpha LUT (`UaToAa`, 65536 bytes).
    pub ua_to_aa: Option<Vec<u8>>,
    /// 16-bit to 8-bit conversion LUT (`Bitdepth16To8`, 65536 bytes).
    pub bitdepth_16_to_8: Option<Vec<u8>>,
    /// YCbCr-to-RGB color converter (`ycbcr`).
    pub ycbcr_to_rgb: Option<Box<YCbCrToRgb>>,
    /// CIE L*a*b*-to-RGB color converter (`cielab`).
    pub cielab_to_rgb: Option<Box<CieLabToRgb>>,
}

/// Read-only context passed to [`RgbaPutSink`] implementations.
#[derive(Debug, Clone, Copy)]
pub struct PutContext<'a> {
    /// Active image metadata.
    pub meta: &'a RgbaImageMeta,
    /// Configured LUTs and color converters.
    pub luts: &'a RgbaLuts,
    /// Source strip/tile row stride in pixels (`valid_w + fromskew + src_x`).
    pub src_stride_pixels: u32,
    /// Horizontal pixel offset inside the decoded strip/tile buffer (`0` when aligned).
    pub src_x: u32,
    /// Vertical row offset inside the decoded strip/tile buffer (`0` when aligned).
    pub src_y: u32,
    /// Effective photometric used by pixel dispatch (e.g. `RGB` for JPEG-upsampled YCbCr).
    pub effective_photometric: u16,
    /// Effective bits per sample used by pixel dispatch.
    pub effective_bps: u16,
    /// Effective samples per pixel used by pixel dispatch.
    pub effective_spp: u16,
    /// Active orientation flip flags.
    pub flip: OrientFlip,
    /// `true` when `red_cmap` came from a missing-ColorMap fallback vs explicit `ColorMap`.
    pub missing_colormap: bool,
}

/// Destination coordinates and skew parameters matching LibTIFF `put` callbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PutRect {
    /// Destination X coordinate in the clipped image window (`0` for strips/tiles).
    pub x: u32,
    /// Destination Y coordinate in the clipped image window.
    pub y: u32,
    /// Width of the region to convert in pixels.
    pub w: u32,
    /// Height of the region to convert in rows.
    pub h: u32,
    /// Source horizontal skew in pixels after each converted row.
    pub fromskew: i32,
    /// Destination `raster` skew in `u32` elements after writing `w` pixels per row.
    pub toskew: i32,
    /// Starting index into `raster` for row `0` of this region.
    pub base_index: usize,
}

impl PutRect {
    /// Computes the destination slice of `w` pixels for `row_idx` (`0..h`).
    #[inline]
    pub fn dst_row_mut<'a>(&self, raster: &'a mut [u32], row_idx: usize) -> &'a mut [u32] {
        let w = self.w as usize;
        let row_step = (w as isize) + (self.toskew as isize);
        let start = ((self.base_index as isize) + (row_idx as isize) * row_step) as usize;
        &mut raster[start..start + w]
    }
}

/// Four separate sample-plane slices passed to [`RgbaPutSink::put_separate`].
#[derive(Debug, Clone, Copy)]
pub struct SeparatePlanes<'a> {
    /// Plane 0 (Red, Gray, Cyan, or Y).
    pub p0: &'a [u8],
    /// Plane 1 (Green, Alpha, Magenta, or Cb).
    pub p1: &'a [u8],
    /// Plane 2 (Blue, Yellow, or Cr).
    pub p2: &'a [u8],
    /// Plane 3 (Alpha or Key/Black), empty when absent.
    pub p3: &'a [u8],
}

/// Trait abstracting LibTIFF `TIFFRGBAImage.put.contig` and `TIFFRGBAImage.put.separate`.
pub trait RgbaPutSink {
    /// Converts `rect.w x rect.h` pixels from contiguous source bytes `cp` into `raster`.
    fn put_contig(
        &mut self,
        ctx: &PutContext<'_>,
        raster: &mut [u32],
        rect: PutRect,
        cp: &[u8],
    ) -> TiffResult<()>;

    /// Converts `rect.w x rect.h` pixels from separate planar buffers into `raster`.
    fn put_separate(
        &mut self,
        ctx: &PutContext<'_>,
        raster: &mut [u32],
        rect: PutRect,
        planes: SeparatePlanes<'_>,
    ) -> TiffResult<()>;
}

/// Default packed-ABGR `u32` put sink matching upstream `tif_getimage.c`.
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultAbgrPut;

impl RgbaPutSink for DefaultAbgrPut {
    fn put_contig(
        &mut self,
        ctx: &PutContext<'_>,
        raster: &mut [u32],
        rect: PutRect,
        cp: &[u8],
    ) -> TiffResult<()> {
        crate::put_contig::put_contig_default(ctx, raster, rect, cp)
    }

    fn put_separate(
        &mut self,
        ctx: &PutContext<'_>,
        raster: &mut [u32],
        rect: PutRect,
        planes: SeparatePlanes<'_>,
    ) -> TiffResult<()> {
        crate::put_separate::put_separate_default(ctx, raster, rect, planes)
    }
}

/// Source data passed to a [`CustomPutHook`] closure.
#[derive(Debug, Clone, Copy)]
pub enum PutHookSource<'a> {
    /// Contiguous sample bytes (`put.contig`).
    Contig(&'a [u8]),
    /// Separate planar buffers (`put.separate`).
    Separate(SeparatePlanes<'a>),
}

/// Adapter turning any closure into a [`RgbaPutSink`] without boilerplate.
pub struct CustomPutHook<F> {
    callback: F,
}

impl<F> CustomPutHook<F>
where
    F: FnMut(&PutContext<'_>, &mut [u32], PutRect, PutHookSource<'_>) -> TiffResult<()>,
{
    /// Creates a [`CustomPutHook`] wrapping `callback`.
    pub fn new(callback: F) -> Self {
        Self { callback }
    }
}

impl<F> RgbaPutSink for CustomPutHook<F>
where
    F: FnMut(&PutContext<'_>, &mut [u32], PutRect, PutHookSource<'_>) -> TiffResult<()>,
{
    fn put_contig(
        &mut self,
        ctx: &PutContext<'_>,
        raster: &mut [u32],
        rect: PutRect,
        cp: &[u8],
    ) -> TiffResult<()> {
        (self.callback)(ctx, raster, rect, PutHookSource::Contig(cp))
    }

    fn put_separate(
        &mut self,
        ctx: &PutContext<'_>,
        raster: &mut [u32],
        rect: PutRect,
        planes: SeparatePlanes<'_>,
    ) -> TiffResult<()> {
        (self.callback)(ctx, raster, rect, PutHookSource::Separate(planes))
    }
}
