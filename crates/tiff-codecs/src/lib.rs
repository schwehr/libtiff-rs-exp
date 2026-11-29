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

#![deny(unsafe_code)]

pub mod ccitt;
pub mod codec;
#[allow(unsafe_code)]
pub mod deflate;
pub mod dump;
#[allow(unsafe_code)]
pub mod jbig_codec;
#[allow(unsafe_code)]
pub mod jpeg_codec;
#[allow(unsafe_code)]
pub mod lerc_codec;
pub mod logluv;
#[allow(unsafe_code)]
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
#[allow(unsafe_code)]
pub mod webp_codec;
#[allow(unsafe_code)]
pub mod zlib_raw;
#[allow(unsafe_code)]
pub mod zstd_codec;

pub use ccitt::CcittCodec;
pub use codec::{
    ChunkInfo, CodecHooksAdapter, CompressionBombGuard, CompressionCodec, UserChunkLayout,
};
pub use deflate::DeflateCodec;
pub use dump::DumpCodec;
pub use jbig_codec::JbigCodec;
pub use jpeg_codec::JpegCodec;
pub use lerc_codec::LercCodec;
pub use logluv::SgiLogCodec;
pub use lzma_codec::LzmaCodec;
pub use lzw::LzwCodec;
pub use next::NextCodec;
pub use ojpeg_codec::OjpegCodec;
pub use packbits::PackBitsCodec;
pub use pipeline::TiffPipeline;
pub use pixarlog::PixarLogCodec;
pub use predictor::{PredictorContext, PredictorKind};
pub use registry::{CodecRegistry, RegistryRef};
pub use thunderscan::ThunderScanCodec;
pub use webp_codec::WebpCodec;
pub use zstd_codec::ZstdCodec;

#[cfg(test)]
mod lib_tests;
#[cfg(test)]
mod stage4_tests;

/// Smoke check confirming linkage with `tiff-io`.
pub fn codecs_version() -> &'static str {
    tiff_io::io_version()
}

/// Smoke check confirming `jpeg_bridge.c` linkage in `tiff-codecs`.
pub fn jpeg_bridge_ready() -> bool {
    jpeg_codec::bridge_abi_marker() == 1
}
