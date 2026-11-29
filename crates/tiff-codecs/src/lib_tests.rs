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

use super::*;
use tiff_io::codec_hooks::CodecFactory;

#[test]
fn test_codecs_version() {
    assert_eq!(codecs_version(), "4.7.2");
    assert!(jpeg_bridge_ready());
}

#[test]
fn test_default_registry_reexports() {
    let reg = CodecRegistry::default_registry();
    let expected_count = if cfg!(feature = "jbig") { 21 } else { 20 };
    assert_eq!(reg.configured_codecs().len(), expected_count);
    assert!(reg.is_configured(tiff_core::tags::COMPRESSION_NONE));
    assert!(reg.is_configured(tiff_core::tags::COMPRESSION_LZW));
    assert!(reg.is_configured(tiff_core::tags::COMPRESSION_PACKBITS));
    for scheme in [
        tiff_core::tags::COMPRESSION_OJPEG,
        tiff_core::tags::COMPRESSION_JPEG,
        tiff_core::tags::COMPRESSION_ADOBE_DEFLATE,
        tiff_core::tags::COMPRESSION_DEFLATE,
        tiff_core::tags::COMPRESSION_LERC,
        tiff_core::tags::COMPRESSION_LZMA,
        tiff_core::tags::COMPRESSION_ZSTD,
        tiff_core::tags::COMPRESSION_WEBP,
    ] {
        assert!(reg.is_configured(scheme));
    }
    assert_eq!(
        reg.is_configured(tiff_core::tags::COMPRESSION_JBIG),
        cfg!(feature = "jbig")
    );

    // Crate-root exports match canonical home-module definitions.
    let _: fn() -> CcittCodec = crate::ccitt::CcittCodec::fax4;
    let _: fn() -> DeflateCodec = crate::deflate::DeflateCodec::adobe_deflate;
    let _: fn() -> JpegCodec = crate::jpeg_codec::JpegCodec::new;
    let _: fn() -> OjpegCodec = crate::ojpeg_codec::OjpegCodec::new;
    let _: fn() -> WebpCodec = crate::webp_codec::WebpCodec::new;
    let _: fn() -> LercCodec = crate::lerc_codec::LercCodec::new;
    let _: fn() -> JbigCodec = crate::jbig_codec::JbigCodec::new;
    let _: fn() -> ZstdCodec = crate::zstd_codec::ZstdCodec::new;
    let _: fn() -> LzmaCodec = crate::lzma_codec::LzmaCodec::new;
    let _: fn() -> PixarLogCodec = crate::pixarlog::PixarLogCodec::new;
    let _: fn() -> SgiLogCodec = crate::logluv::SgiLogCodec::log32;
    let _: NextCodec = crate::next::NextCodec;
    let _: ThunderScanCodec = crate::thunderscan::ThunderScanCodec;
}
