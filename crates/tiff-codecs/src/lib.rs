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

//! TIFF compression codecs, predictors, and strip/tile/scanline I/O pipeline.

pub mod ccitt;
pub mod codec;
pub mod deflate;
pub mod dump;
pub mod jbig_codec;
pub mod jpeg_codec;
pub mod lerc_codec;
pub mod logluv;
pub mod lzma_codec;
pub mod lzw;
pub mod next;
pub mod ojpeg_codec;
pub mod packbits;
pub mod pipeline;
pub mod pixarlog;
pub mod predictor;
pub mod registry;
pub mod thunderscan;
pub mod webp_codec;
pub mod zlib_raw;
pub mod zstd_codec;

pub use codec::{
    ChunkInfo, CodecHooksAdapter, CompressionBombGuard, CompressionCodec, UserChunkLayout,
};
pub use deflate::DeflateCodec;
pub use dump::DumpCodec;
pub use jbig_codec::JbigCodec;
pub use jpeg_codec::JpegCodec;
pub use lerc_codec::LercCodec;
pub use lzma_codec::LzmaCodec;
pub use lzw::LzwCodec;
pub use ojpeg_codec::OjpegCodec;
pub use packbits::PackBitsCodec;
pub use pipeline::TiffPipeline;
pub use predictor::{PredictorContext, PredictorKind};
pub use registry::{
    CcittCodec, CodecRegistry, NextCodec, PixarLogCodec, RegistryRef, SgiLogCodec, ThunderScanCodec,
};
pub use webp_codec::WebpCodec;
pub use zstd_codec::ZstdCodec;

#[cfg(test)]
mod lib_tests;
#[cfg(test)]
mod stage4_tests;

extern "C" {
    fn libtiff_rs_jpeg_bridge_abi_marker() -> std::ffi::c_int;
}

/// Smoke check confirming linkage with `tiff-io`.
pub fn codecs_version() -> &'static str {
    tiff_io::io_version()
}

/// Smoke check confirming `jpeg_bridge.c` linkage in `tiff-codecs`.
pub fn jpeg_bridge_ready() -> bool {
    // SAFETY: Pure C marker function taking no pointers and returning an int.
    unsafe { libtiff_rs_jpeg_bridge_abi_marker() == 1 }
}
