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

use std::borrow::Cow;
use std::mem::size_of;
use std::sync::OnceLock;

use tiff_core::alloc::AllocTracker;
use tiff_core::color::{CieLabToRgb, YCbCrToRgb};
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags;

/// Vertical flip bit in orientation flip flags (matching LibTIFF `FLIP_VERTICALLY`).
pub const FLIP_VERTICALLY: u8 = 0x01;

/// Horizontal flip bit in orientation flip flags (matching LibTIFF `FLIP_HORIZONTALLY`).
pub const FLIP_HORIZONTALLY: u8 = 0x02;

static UA_TO_AA: OnceLock<Box<[u8; 65536]>> = OnceLock::new();
static BITDEPTH_16_TO_8: OnceLock<Box<[u8; 65536]>> = OnceLock::new();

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

/// Returns the shared process-wide cached 65536-byte `UaToAa` LUT.
#[must_use]
pub(crate) fn cached_ua_to_aa() -> &'static [u8] {
    UA_TO_AA
        .get_or_init(|| {
            build_ua_to_aa_lut()
                .into_boxed_slice()
                .try_into()
                .expect("UaToAa LUT is 65536 bytes")
        })
        .as_slice()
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

/// Returns the shared process-wide cached 65536-byte `Bitdepth16To8` LUT.
#[must_use]
pub(crate) fn cached_bitdepth_16_to_8() -> &'static [u8] {
    BITDEPTH_16_TO_8
        .get_or_init(|| {
            build_bitdepth_16_to_8_lut()
                .into_boxed_slice()
                .try_into()
                .expect("Bitdepth16To8 LUT is 65536 bytes")
        })
        .as_slice()
}

fn reserve_tracked_bytes(
    tracker: &mut AllocTracker,
    count: usize,
    elem_size: usize,
    module: &'static str,
) -> TiffResult<usize> {
    let Some(bytes) = count.checked_mul(elem_size) else {
        return Err(TiffError::integer_overflow(module));
    };
    if isize::try_from(bytes).is_err() {
        return Err(TiffError::integer_overflow(module));
    }
    tracker.check_limit(bytes, module)?;
    Ok(bytes)
}

/// Allocates a `Vec<T>` fallibly while accounting for its byte size in `tracker`.
pub(crate) fn try_alloc_tracked_vec<T: Clone>(
    tracker: &mut AllocTracker,
    count: usize,
    init: T,
    module: &'static str,
) -> TiffResult<(Vec<T>, usize)> {
    debug_assert!(count > 0);
    let bytes = reserve_tracked_bytes(tracker, count, size_of::<T>(), module)?;
    let mut vec = Vec::new();
    if vec.try_reserve_exact(count).is_err() {
        return Err(TiffError::out_of_memory(module, bytes));
    }
    vec.resize(count, init);
    tracker.record_alloc(bytes as isize, module)?;
    Ok((vec, bytes))
}

fn fill_bw_maps(bps: u16, photometric: u16, map: &mut [u8], table: &mut [u32]) {
    let max_sample = map.len() - 1;
    for (i, slot) in map.iter_mut().enumerate() {
        let scaled = ((i * 255) / max_sample) as u8;
        *slot = if photometric == tags::PHOTOMETRIC_MINISWHITE {
            255 - scaled
        } else {
            scaled
        };
    }
    if bps < 8 {
        let bps_usize = bps as usize;
        let pp_byte = 8usize / bps_usize;
        let shift_init = 8 - bps_usize;
        for byte in 0usize..256 {
            for k in 0..pp_byte {
                let sample = (byte >> (shift_init - k * bps_usize)) & max_sample;
                let g = map[sample];
                table[byte * pp_byte + k] = rgba_pack(g, g, g, 0xff);
            }
        }
    } else {
        for (i, &g) in map.iter().enumerate() {
            table[i] = rgba_pack(g, g, g, 0xff);
        }
    }
}

/// Builds grayscale `Map` (`2..=256` entries) and packed `BWmap` (`256 * (8/bps.min(8))` ABGR entries).
///
/// Returns `(Vec::new(), None)` if `bps` is not one of `1, 2, 4, 8, 16`.
#[must_use]
pub fn build_bw_maps(bps: u16, photometric: u16) -> (Vec<u8>, Option<Vec<u32>>) {
    if !matches!(bps, 1 | 2 | 4 | 8 | 16) {
        return (Vec::new(), None);
    }
    let map_len = if bps == 16 { 256 } else { 1usize << bps };
    let bw_len = if bps < 8 {
        256 * (8usize / (bps as usize))
    } else {
        256
    };
    let mut map = vec![0u8; map_len];
    let mut table = vec![0u32; bw_len];
    fill_bw_maps(bps, photometric, &mut map, &mut table);
    (map, Some(table))
}

/// Fallible, tracker-accounted variant of [`build_bw_maps`].
pub(crate) fn try_build_bw_maps(
    bps: u16,
    photometric: u16,
    tracker: &mut AllocTracker,
) -> TiffResult<(Vec<u8>, Vec<u32>, usize)> {
    const MOD: &str = "TIFFRGBAImageBegin";
    if !matches!(bps, 1 | 2 | 4 | 8 | 16) {
        return Err(TiffError::Unsupported(format!(
            "Unsupported grayscale BitsPerSample={bps}"
        )));
    }
    let map_len = if bps == 16 { 256 } else { 1usize << bps };
    let bw_len = if bps < 8 {
        256 * (8usize / (bps as usize))
    } else {
        256
    };
    let (mut map, b_map) = try_alloc_tracked_vec(tracker, map_len, 0u8, MOD)?;
    let (mut table, b_tab) = match try_alloc_tracked_vec(tracker, bw_len, 0u32, MOD) {
        Ok(v) => v,
        Err(e) => {
            tracker.record_free(b_map);
            return Err(e);
        }
    };
    fill_bw_maps(bps, photometric, &mut map, &mut table);
    Ok((map, table, b_map + b_tab))
}

pub(crate) fn fill_palette_maps(
    bps: u16,
    src: [&[u16]; 3],
    dst: [&mut [u8]; 3],
    pal_map: Option<&mut [u32]>,
) -> bool {
    let [red, green, blue] = src;
    let [r8, g8, b8] = dst;
    let n = 1usize << bps;
    let is_16bit = red[..n]
        .iter()
        .chain(&green[..n])
        .chain(&blue[..n])
        .any(|&v| v >= 256);
    for i in 0..n {
        if is_16bit {
            r8[i] = (red[i] >> 8) as u8;
            g8[i] = (green[i] >> 8) as u8;
            b8[i] = (blue[i] >> 8) as u8;
        } else {
            r8[i] = red[i] as u8;
            g8[i] = green[i] as u8;
            b8[i] = blue[i] as u8;
        }
    }
    if let Some(table) = pal_map {
        let bps_usize = bps as usize;
        let pp_byte = 8usize / bps_usize;
        let shift_init = 8 - bps_usize;
        let mask = n - 1;
        for byte in 0usize..256 {
            for k in 0..pp_byte {
                let idx = (byte >> (shift_init - k * bps_usize)) & mask;
                table[byte * pp_byte + k] = rgba_pack(r8[idx], g8[idx], b8[idx], 0xff);
            }
        }
    }
    !is_16bit
}

/// Converts 16-bit palette channels to 8-bit (`val >> 8` when any entry `>= 256`,
/// or `val as u8` for old-style 8-bit colormaps matching `checkcmap`/`cvtColorMap`)
/// and constructs `PALmap` for packed `1/2/4/8`-bit palette images.
///
/// Returns empty vectors and `None` if `bps` is not in `1, 2, 4, 8, 16` or any
/// channel slice is shorter than `1 << bps`.
#[must_use]
pub fn build_palette_maps(
    bps: u16,
    red: &[u16],
    green: &[u16],
    blue: &[u16],
) -> (Vec<u8>, Vec<u8>, Vec<u8>, Option<Vec<u32>>) {
    if !matches!(bps, 1 | 2 | 4 | 8 | 16) {
        return (Vec::new(), Vec::new(), Vec::new(), None);
    }
    let n = 1usize << bps;
    if red.len() < n || green.len() < n || blue.len() < n {
        return (Vec::new(), Vec::new(), Vec::new(), None);
    }
    let mut r8 = vec![0u8; n];
    let mut g8 = vec![0u8; n];
    let mut b8 = vec![0u8; n];
    let mut pal_map = if bps <= 8 {
        Some(vec![0u32; 256 * (8usize / (bps as usize))])
    } else {
        None
    };
    fill_palette_maps(
        bps,
        [red, green, blue],
        [&mut r8, &mut g8, &mut b8],
        pal_map.as_deref_mut(),
    );
    (r8, g8, b8, pal_map)
}

/// Public metadata describing an active [`crate::RgbaImage`] configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RgbaImageMeta {
    /// TIFF image width in pixels.
    pub width: u32,
    /// TIFF image height in pixels.
    pub height: u32,
    /// Effective bits per sample used while decoding pixels (`8` for LogL/LogLuv).
    pub bitspersample: u16,
    /// Effective samples per pixel used while decoding pixels.
    pub samplesperpixel: u16,
    /// Sample format (`SAMPLEFORMAT_*`).
    pub sampleformat: u16,
    /// Effective LibTIFF `TIFFRGBAImage.photometric` (`MINISBLACK` for LogL, `RGB` for LogLuv/JPEG YCbCr).
    pub photometric: u16,
    /// Dispatch photometric used internally by default put kernels (`LOGL`/`LOGLUV` preserved).
    pub effective_photometric: u16,
    /// Original / fallback directory photometric prior to JPEG/LogL overrides.
    pub source_photometric: u16,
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
    /// `true` when decoded data is chunky (`PLANARCONFIG_CONTIG` or `samplesperpixel == 1`).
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
    /// Packed ABGR lookup table for grayscale (`BWmap`).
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
    pub ua_to_aa: Option<Cow<'static, [u8]>>,
    /// 16-bit to 8-bit conversion LUT (`Bitdepth16To8`, 65536 bytes).
    pub bitdepth_16_to_8: Option<Cow<'static, [u8]>>,
    /// YCbCr-to-RGB color converter (`ycbcr`).
    pub ycbcr_to_rgb: Option<Box<YCbCrToRgb>>,
    /// CIE L*a*b*-to-RGB color converter (`cielab`).
    pub cielab_to_rgb: Option<Box<CieLabToRgb>>,
}

/// Read-only context passed to [`RgbaPutSink`] implementations.
///
/// Both `cp` (in `put_contig`) and `planes` (in `put_separate`) are pre-sliced at
/// LibTIFF's exact `pos` (`src_offset_bytes`) so kernels read from `(0, 0)` with
/// row stride `rect.w + rect.fromskew` pixels.
#[derive(Debug, Clone, Copy)]
pub struct PutContext<'a> {
    /// Active image metadata.
    pub meta: &'a RgbaImageMeta,
    /// Configured LUTs and color converters.
    pub luts: &'a RgbaLuts,
    /// Byte offset `pos` inside the decoded chunk buffer where `cp` / `p0` starts.
    pub src_offset_bytes: usize,
    /// Sub-byte bit phase (`0..8`) inside the first byte of each row when `bps < 8`.
    pub src_bit_offset: u8,
    /// Sub-MCU horizontal/vertical phase `[x_off, y_off]` inside the first YCbCr MCU.
    pub src_mcu_offset: [u8; 2],
    /// Source-relative row offset (`dy`, `0..valid_h`) inside the clipped window.
    pub source_row: u32,
    /// Destination row index in `raster` corresponding to `rect.base_index`.
    pub raster_row: u32,
    /// Effective photometric used by pixel dispatch (e.g. `RGB` for JPEG-upsampled YCbCr).
    pub effective_photometric: u16,
    /// Effective bits per sample used by pixel dispatch.
    pub effective_bps: u16,
    /// Effective samples per pixel used by pixel dispatch.
    pub effective_spp: u16,
    /// Active orientation flip flags.
    pub flip: OrientFlip,
}

/// Destination coordinates and skew parameters matching LibTIFF `put` callbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PutRect {
    /// Destination X coordinate in the clipped image window (`0` for strips/tiles).
    pub x: u32,
    /// Destination Y coordinate matching LibTIFF's `put` `y` (`valid_h - 1 - dy` when vertically flipped).
    pub y: u32,
    /// Width of the region to convert in pixels.
    pub w: u32,
    /// Height of the region to convert in rows.
    pub h: u32,
    /// Source horizontal skew in pixels after each converted row (`src_stride - w`).
    pub fromskew: i64,
    /// Destination `raster` skew in `u32` elements after writing `w` pixels per row.
    pub toskew: i64,
    /// Starting index into `raster` for row `0` of this region.
    pub base_index: usize,
}

/// Pre-validated destination raster accessor across rows `0..h` of a [`PutRect`].
pub(crate) struct CheckedRasterDst<'a> {
    raster: &'a mut [u32],
    w: usize,
    base: usize,
    row_step: isize,
}

impl CheckedRasterDst<'_> {
    /// Returns the mutable destination slice for row `row_idx` (`0..h`).
    #[inline]
    pub(crate) fn row_mut(&mut self, row_idx: usize) -> &mut [u32] {
        let start = (self.base as isize + (row_idx as isize) * self.row_step) as usize;
        &mut self.raster[start..start + self.w]
    }
}

impl PutRect {
    fn checked_row_bounds(&self, row_idx: usize) -> TiffResult<(usize, usize, isize)> {
        let w = self.w as usize;
        let (Ok(w_isize), Ok(toskew_isize), Ok(row_idx_isize), Ok(base_isize)) = (
            isize::try_from(w),
            isize::try_from(self.toskew),
            isize::try_from(row_idx),
            isize::try_from(self.base_index),
        ) else {
            return Err(TiffError::integer_overflow("PutRect::try_dst_row_mut"));
        };
        let Some(row_step) = w_isize.checked_add(toskew_isize) else {
            return Err(TiffError::integer_overflow("PutRect::try_dst_row_mut"));
        };
        let Some(offset) = row_idx_isize.checked_mul(row_step) else {
            return Err(TiffError::integer_overflow("PutRect::try_dst_row_mut"));
        };
        let Some(start_isize) = base_isize.checked_add(offset) else {
            return Err(TiffError::integer_overflow("PutRect::try_dst_row_mut"));
        };
        let Ok(start) = usize::try_from(start_isize) else {
            return Err(TiffError::invalid_argument(
                "PutRect::try_dst_row_mut",
                "Negative raster row index",
            ));
        };
        match start.checked_add(w) {
            Some(end) => Ok((start, end, row_step)),
            None => Err(TiffError::integer_overflow("PutRect::try_dst_row_mut")),
        }
    }

    /// Pre-validates destination row bounds for `0..self.h` and returns a fast row accessor.
    pub(crate) fn prepare_dst<'a>(&self, raster: &'a mut [u32]) -> TiffResult<CheckedRasterDst<'a>> {
        let w = self.w as usize;
        let h = self.h as usize;
        if h == 0 {
            return Ok(CheckedRasterDst {
                raster,
                w,
                base: self.base_index,
                row_step: 0,
            });
        }
        let (_, end0, row_step) = self.checked_row_bounds(0)?;
        let (_, end_last, _) = if h > 1 {
            self.checked_row_bounds(h - 1)?
        } else {
            (0, end0, row_step)
        };
        if end0 > raster.len() || end_last > raster.len() {
            return Err(TiffError::invalid_argument(
                "PutRect::try_dst_row_mut",
                "Raster buffer length exceeded",
            ));
        }
        Ok(CheckedRasterDst {
            raster,
            w,
            base: self.base_index,
            row_step,
        })
    }

    /// Computes the destination slice of `w` pixels for `row_idx` (`0..h`),
    /// returning an error instead of panicking on overflow or out-of-bounds.
    #[inline]
    pub fn try_dst_row_mut<'a>(
        &self,
        raster: &'a mut [u32],
        row_idx: usize,
    ) -> TiffResult<&'a mut [u32]> {
        let (start, end, _) = self.checked_row_bounds(row_idx)?;
        match raster.get_mut(start..end) {
            Some(row) => Ok(row),
            None => Err(TiffError::invalid_argument(
                "PutRect::try_dst_row_mut",
                "Raster buffer length exceeded",
            )),
        }
    }

    /// Computes the destination slice of `w` pixels for `row_idx` (`0..h`).
    ///
    /// Prefer [`Self::try_dst_row_mut`] for fallible error handling.
    #[inline]
    pub fn dst_row_mut<'a>(&self, raster: &'a mut [u32], row_idx: usize) -> &'a mut [u32] {
        self.try_dst_row_mut(raster, row_idx)
            .expect("PutRect::dst_row_mut out of bounds")
    }
}

/// Four separate sample-plane slices passed to [`RgbaPutSink::put_separate`].
#[derive(Debug, Clone, Copy)]
pub struct SeparatePlanes<'a> {
    /// Plane 0 (Red, Gray, Cyan, or Y).
    pub p0: &'a [u8],
    /// Plane 1 (Green, Gray alias, Magenta, or Cb).
    pub p1: &'a [u8],
    /// Plane 2 (Blue, Gray alias, Yellow, or Cr).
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
