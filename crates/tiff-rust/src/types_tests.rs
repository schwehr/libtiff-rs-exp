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

use std::sync::Arc;

use tiff_codecs::{CodecRegistry, TiffPipeline};
use tiff_core::alloc::OpenOptions;
use tiff_core::error::TiffError;
use tiff_core::tags;
use tiff_io::header::Endian;
use tiff_io::stream::{MemoryIo, VecDiagnosticHandler};
use tiff_rgba::rgba_pack;

use super::*;

#[test]
fn test_compression_roundtrip() {
    assert_eq!(Compression::default(), Compression::None);
    let cases = [
        (Compression::None, tags::COMPRESSION_NONE),
        (Compression::CcittRle, tags::COMPRESSION_CCITTRLE),
        (Compression::CcittFax3, tags::COMPRESSION_CCITTFAX3),
        (Compression::CcittFax4, tags::COMPRESSION_CCITTFAX4),
        (Compression::Lzw, tags::COMPRESSION_LZW),
        (Compression::Ojpeg, tags::COMPRESSION_OJPEG),
        (Compression::Jpeg, tags::COMPRESSION_JPEG),
        (Compression::AdobeDeflate, tags::COMPRESSION_ADOBE_DEFLATE),
        (Compression::Deflate, tags::COMPRESSION_DEFLATE),
        (Compression::Next, tags::COMPRESSION_NEXT),
        (Compression::CcittRlew, tags::COMPRESSION_CCITTRLEW),
        (Compression::PackBits, tags::COMPRESSION_PACKBITS),
        (Compression::ThunderScan, tags::COMPRESSION_THUNDERSCAN),
        (Compression::PixarLog, tags::COMPRESSION_PIXARLOG),
        (Compression::SgiLog, tags::COMPRESSION_SGILOG),
        (Compression::SgiLog24, tags::COMPRESSION_SGILOG24),
        (Compression::Lzma, tags::COMPRESSION_LZMA),
        (Compression::Lerc, tags::COMPRESSION_LERC),
        (Compression::Jbig, tags::COMPRESSION_JBIG),
        (Compression::Zstd, tags::COMPRESSION_ZSTD),
        (Compression::Webp, tags::COMPRESSION_WEBP),
        (Compression::Custom(42_424), 42_424),
    ];
    for (variant, raw) in cases {
        assert_eq!(variant.as_u16(), raw);
        assert_eq!(u16::from(variant), raw);
        assert_eq!(Compression::from_u16(raw), variant);
        assert_eq!(Compression::from(raw), variant);
    }
}

#[test]
fn test_photometric_roundtrip() {
    assert_eq!(Photometric::default(), Photometric::MinIsBlack);
    let cases = [
        (Photometric::MinIsWhite, tags::PHOTOMETRIC_MINISWHITE),
        (Photometric::MinIsBlack, tags::PHOTOMETRIC_MINISBLACK),
        (Photometric::Rgb, tags::PHOTOMETRIC_RGB),
        (Photometric::Palette, tags::PHOTOMETRIC_PALETTE),
        (Photometric::Mask, tags::PHOTOMETRIC_MASK),
        (Photometric::Separated, tags::PHOTOMETRIC_SEPARATED),
        (Photometric::YCbCr, tags::PHOTOMETRIC_YCBCR),
        (Photometric::CieLab, tags::PHOTOMETRIC_CIELAB),
        (Photometric::IccLab, tags::PHOTOMETRIC_ICCLAB),
        (Photometric::ItuLab, tags::PHOTOMETRIC_ITULAB),
        (Photometric::LogL, tags::PHOTOMETRIC_LOGL),
        (Photometric::LogLuv, tags::PHOTOMETRIC_LOGLUV),
        (
            Photometric::Custom(tags::PHOTOMETRIC_CFA),
            tags::PHOTOMETRIC_CFA,
        ),
    ];
    for (variant, raw) in cases {
        assert_eq!(variant.as_u16(), raw);
        assert_eq!(u16::from(variant), raw);
        assert_eq!(Photometric::from_u16(raw), variant);
        assert_eq!(Photometric::from(raw), variant);
    }
}

#[test]
fn test_planar_predictor_sample_format_and_tiff_format_roundtrip() {
    assert_eq!(PlanarConfig::default(), PlanarConfig::Contig);
    for (v, raw) in [
        (PlanarConfig::Contig, tags::PLANARCONFIG_CONTIG),
        (PlanarConfig::Separate, tags::PLANARCONFIG_SEPARATE),
        (PlanarConfig::Unknown(99), 99),
    ] {
        assert_eq!(v.as_u16(), raw);
        assert_eq!(u16::from(v), raw);
        assert_eq!(PlanarConfig::from_u16(raw), v);
        assert_eq!(PlanarConfig::from(raw), v);
    }

    assert_eq!(Predictor::default(), Predictor::None);
    for (v, raw) in [
        (Predictor::None, tags::PREDICTOR_NONE),
        (Predictor::Horizontal, tags::PREDICTOR_HORIZONTAL),
        (Predictor::FloatingPoint, tags::PREDICTOR_FLOATINGPOINT),
        (Predictor::Unknown(34892), 34892),
        (Predictor::Unknown(34893), 34893),
        (Predictor::Unknown(34894), 34894),
        (Predictor::Unknown(7), 7),
    ] {
        assert_eq!(v.as_u16(), raw);
        assert_eq!(u16::from(v), raw);
        assert_eq!(Predictor::from_u16(raw), v);
        assert_eq!(Predictor::from(raw), v);
    }

    assert_eq!(SampleFormat::default(), SampleFormat::Uint);
    for (v, raw) in [
        (SampleFormat::Uint, tags::SAMPLEFORMAT_UINT),
        (SampleFormat::Int, tags::SAMPLEFORMAT_INT),
        (SampleFormat::IeeeFp, tags::SAMPLEFORMAT_IEEEFP),
        (SampleFormat::Void, tags::SAMPLEFORMAT_VOID),
        (SampleFormat::ComplexInt, tags::SAMPLEFORMAT_COMPLEXINT),
        (SampleFormat::ComplexFp, tags::SAMPLEFORMAT_COMPLEXIEEEFP),
        (SampleFormat::Custom(99), 99),
    ] {
        assert_eq!(v.as_u16(), raw);
        assert_eq!(u16::from(v), raw);
        assert_eq!(SampleFormat::from_u16(raw), v);
        assert_eq!(SampleFormat::from(raw), v);
    }

    assert_eq!(TiffFormat::default(), TiffFormat::Classic);
    for (v, raw) in [
        (TiffFormat::Classic, tags::TIFF_VERSION_CLASSIC),
        (TiffFormat::BigTiff, tags::TIFF_VERSION_BIG),
    ] {
        assert_eq!(v.as_u16(), raw);
        assert_eq!(u16::from(v), raw);
        assert_eq!(TiffFormat::from_u16(raw), Some(v));
        assert_eq!(TiffFormat::try_from(raw).unwrap(), v);
    }
    assert_eq!(TiffFormat::from_u16(44), None);
    assert!(matches!(
        TiffFormat::try_from(44),
        Err(TiffError::InvalidHeader(_))
    ));
}

#[test]
fn test_open_config_builder_and_mode_strings() {
    let custom_opts = OpenOptions::new()
        .with_max_single_mem_alloc(1024)
        .with_max_cumulated_mem_alloc(2048)
        .with_warn_about_unknown_tags(true);
    let diag = Arc::new(VecDiagnosticHandler::new());
    let reg = CodecRegistry::new();

    let cfg = TiffOpenConfig::new()
        .with_open_options(custom_opts)
        .with_max_single_mem_alloc(4096)
        .with_max_cumulated_mem_alloc(8192)
        .with_warn_about_unknown_tags(true)
        .with_max_compression_ratio(50)
        .with_strip_chop(false)
        .with_lazy_striles(true)
        .with_defer_striles(true)
        .with_stop_on_error(false)
        .with_endian(Endian::Big)
        .with_format(TiffFormat::BigTiff)
        .with_codec_registry(reg)
        .with_diagnostics(diag);

    assert_eq!(cfg.open_options().max_single_mem_alloc, 4096);
    assert_eq!(cfg.open_options().max_cumulated_mem_alloc, 8192);
    assert!(cfg.open_options().warn_about_unknown_tags);
    assert_eq!(cfg.max_compression_ratio(), 50);
    assert!(!cfg.strip_chop());
    assert!(cfg.lazy_striles());
    assert!(cfg.defer_striles());
    assert!(!cfg.stop_on_error());
    assert_eq!(cfg.endian(), Some(Endian::Big));
    assert_eq!(cfg.format(), Some(TiffFormat::BigTiff));
    assert!(!cfg.codec_registry().configured_codecs().is_empty());
    assert_eq!(cfg.as_ref().max_compression_ratio(), 50);
    assert!(format!("{cfg:?}").contains("TiffOpenConfig"));

    assert_eq!(cfg.mode_string("r"), "rb8cO");
    assert_eq!(cfg.mode_string("w"), "wb8D");

    let defer_only = TiffOpenConfig::default()
        .with_endian(Endian::Little)
        .with_format(TiffFormat::Classic)
        .with_defer_striles(true);
    assert_eq!(defer_only.mode_string("r"), "rl4D");
    assert_eq!(defer_only.mode_string("r+"), "r+l4D");

    // Verify open_pipeline honors empty vs non-empty name and compression ratio override.
    let pipe = open_pipeline(
        Box::new(MemoryIo::new("test")),
        "",
        "wl",
        &TiffOpenConfig::new().with_max_compression_ratio(25),
    )
    .unwrap();
    assert_eq!(pipe.bomb_guard().max_ratio, 25);
    assert_eq!(pipe.doc().file_name(), "");

    let pipe_named = open_pipeline(
        Box::new(MemoryIo::new("test")),
        "named.tif",
        "wl",
        &TiffOpenConfig::new(),
    )
    .unwrap();
    assert_eq!(pipe_named.doc().file_name(), "named.tif");
}

#[test]
fn test_rgba_buffer_checked_usize_and_tracked_buf() {
    let buf = RgbaBuffer {
        width: 2,
        height: 1,
        valid_width: 2,
        valid_height: 1,
        orientation: Orientation::TopLeft,
        clean: true,
        pixels: vec![rgba_pack(10, 20, 30, 255), rgba_pack(40, 50, 60, 128)],
    };
    assert_eq!(buf.to_rgba8(), vec![10, 20, 30, 255, 40, 50, 60, 128]);
    let def = RgbaBuffer::default();
    assert!(def.clean);
    assert_eq!(def.orientation, Orientation::TopLeft);
    assert_eq!(def.to_rgba8(), Vec::<u8>::new());

    assert_eq!(checked_usize(42, "test").unwrap(), 42);
    assert!(matches!(
        checked_usize(u64::MAX, "test"),
        Err(TiffError::IntegerOverflow { .. })
    ));

    // Verify TrackedBuf accumulates against max_cumulated_mem_alloc and rolls back on error.
    let mut pipe: TiffPipeline = open_pipeline(
        Box::new(MemoryIo::new("tracked")),
        "tracked",
        "wl",
        &TiffOpenConfig::new().with_max_cumulated_mem_alloc(64),
    )
    .unwrap();
    let err: TiffResult<(Vec<u8>, ())> = with_tracked_buf(&mut pipe, 48, "test", |pipe, out| {
        assert_eq!(out.len(), 48);
        assert!(matches!(
            with_tracked_scratch::<u8, ()>(pipe, 32, "test", |_, _| Ok(())),
            Err(TiffError::AllocationLimitExceeded { .. })
        ));
        with_tracked_scratch(pipe, 16, "test", |_, scratch| {
            scratch.fill(7);
            out[..16].copy_from_slice(scratch);
            Ok(())
        })?;
        Err(TiffError::Unsupported("force rollback".into()))
    });
    assert!(err.is_err());
    assert_eq!(pipe.tracker().current_cumulated(), 0);

    let (ok_vec, ()) = with_tracked_buf(&mut pipe, 64, "test", |_, out| {
        out[0] = 99u8;
        Ok(())
    })
    .unwrap();
    assert_eq!(ok_vec.len(), 64);
    assert_eq!(ok_vec[0], 99);
    assert_eq!(pipe.tracker().current_cumulated(), 0);
}
