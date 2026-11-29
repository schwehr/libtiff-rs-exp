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
    read_rgba_tile, read_rgba_tile_ext, RgbaImage,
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
