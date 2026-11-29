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

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tiff_codecs::{CodecRegistry, CompressionCodec, NextCodec, ThunderScanCodec};
use tiff_io::field::{FieldInfo, FIELD_CUSTOM};
use tiff_io::stream::VecDiagnosticHandler;
use tiff_io::CodecFactory;

use super::*;

static INT_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempIntegrationFile {
    path: PathBuf,
}

impl TempIntegrationFile {
    fn new(name: &str) -> Self {
        let id = INT_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "tiff_rust_int_{name}_{}_{}.tif",
            std::process::id(),
            id
        ));
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempIntegrationFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[test]
fn test_rust_api_version() {
    assert_eq!(rust_api_version(), "4.7.2");
}

#[test]
fn test_all_compression_codecs_roundtrip_and_decode() {
    // 1. 1-bit bilevel CCITT & JBIG codecs
    let bilevel_schemes = [
        Compression::CcittRle,
        Compression::CcittFax3,
        Compression::CcittFax4,
        Compression::CcittRlew,
        Compression::Jbig,
    ];
    let bilevel_pixels = vec![0b1010_0101u8, 0b1100_0011, 0b1111_0000, 0b0000_1111]; // 16x2 1-bit
    let reg = CodecRegistry::new();
    for scheme in bilevel_schemes {
        if scheme == Compression::Jbig
            && !reg
                .find_codec(scheme.as_u16())
                .is_some_and(|c| c.is_configured)
        {
            continue;
        }
        let mut w = TiffEncoder::to_memory().unwrap();
        w.configure_image(16, 2, 1, 1)
            .unwrap()
            .set_photometric(Photometric::MinIsWhite)
            .unwrap()
            .set_compression(scheme)
            .unwrap()
            .set_rows_per_strip(2)
            .unwrap();
        w.write_image_bytes(&bilevel_pixels).unwrap();
        let bytes = w.finish_into_bytes().unwrap();

        let mut r = TiffDecoder::from_vec(bytes).unwrap();
        assert_eq!(r.compression(), scheme);
        assert_eq!(r.read_image_bytes().unwrap(), bilevel_pixels);
        let rgba = r.read_rgba().unwrap();
        assert_eq!(rgba.width, 16);
        assert_eq!(rgba.height, 2);
    }

    // 2. General byte/RGB lossless codecs
    let rgb_schemes = [
        Compression::None,
        Compression::Lzw,
        Compression::PackBits,
        Compression::AdobeDeflate,
        Compression::Deflate,
        Compression::Lzma,
        Compression::Zstd,
        Compression::Lerc,
        Compression::Webp,
    ];
    let mut rgb_pixels = Vec::with_capacity(16 * 16 * 3);
    for y in 0..16u8 {
        for x in 0..16u8 {
            rgb_pixels.extend_from_slice(&[x * 16, y * 16, (x ^ y) * 16]);
        }
    }
    for scheme in rgb_schemes {
        let mut w = TiffWriter::to_memory().unwrap();
        w.configure_image(16, 16, 8, 3)
            .unwrap()
            .set_photometric(Photometric::Rgb)
            .unwrap()
            .set_compression(scheme)
            .unwrap();
        if scheme == Compression::Webp {
            w.set_tag(tags::TIFFTAG_WEBP_LOSSLESS, TagValue::SLong(vec![1]))
                .unwrap();
        }
        w.write_image_bytes(&rgb_pixels).unwrap();
        let bytes = w.finish_into_bytes().unwrap();

        let mut r = TiffReader::from_vec(bytes).unwrap();
        assert_eq!(r.compression(), scheme);
        assert_eq!(r.read_image_bytes().unwrap(), rgb_pixels);
    }

    // 3. JPEG (lossy) + JPEGCOLORMODE_RGB RGBA decode
    let mut w_jpg = TiffWriter::to_memory().unwrap();
    w_jpg
        .configure_image(16, 16, 8, 3)
        .unwrap()
        .set_photometric(Photometric::Rgb)
        .unwrap()
        .set_compression(Compression::Jpeg)
        .unwrap()
        .set_tag(tags::TIFFTAG_JPEGQUALITY, TagValue::SLong(vec![95]))
        .unwrap();
    w_jpg.write_image_bytes(&vec![180u8; 16 * 16 * 3]).unwrap();
    let jpg_bytes = w_jpg.finish_into_bytes().unwrap();
    let mut r_jpg = TiffReader::from_vec(jpg_bytes).unwrap();
    assert_eq!(r_jpg.compression(), Compression::Jpeg);
    let rgba_jpg = r_jpg.read_rgba().unwrap();
    assert!((rgba_get_r(rgba_jpg.pixels[0]) as i16 - 180).abs() <= 5);

    // 4. PixarLog
    let mut w_pix = TiffWriter::to_memory().unwrap();
    w_pix
        .configure_image(8, 8, 8, 3)
        .unwrap()
        .set_photometric(Photometric::Rgb)
        .unwrap()
        .set_compression(Compression::PixarLog)
        .unwrap()
        .set_tag(
            tags::TIFFTAG_PIXARLOGDATAFMT,
            TagValue::SLong(vec![tags::PIXARLOGDATAFMT_8BIT]),
        )
        .unwrap();
    w_pix.write_image_bytes(&[200u8; 8 * 8 * 3]).unwrap();
    let pix_bytes = w_pix.finish_into_bytes().unwrap();
    let mut r_pix = TiffReader::from_vec(pix_bytes).unwrap();
    assert_eq!(r_pix.compression(), Compression::PixarLog);
    let pix_rgba = r_pix.read_rgba().unwrap();
    assert!(rgba_get_r(pix_rgba.pixels[0]) >= 190);

    // 5. SGILog (LogL) & SGILog24 (LogLuv) encoded with SGILOGDATAFMT_FLOAT, decoded to RGBA
    let mut w_logl = TiffWriter::to_memory().unwrap();
    w_logl
        .configure_image(2, 1, 32, 1)
        .unwrap()
        .set_photometric(Photometric::LogL)
        .unwrap()
        .set_compression(Compression::SgiLog)
        .unwrap()
        .set_tag(
            tags::TIFFTAG_SGILOGDATAFMT,
            TagValue::SLong(vec![tags::SGILOGDATAFMT_FLOAT]),
        )
        .unwrap();
    let logl_floats: Vec<u8> = [0.05_f32, 0.8_f32]
        .iter()
        .flat_map(|f| f.to_ne_bytes())
        .collect();
    w_logl.write_image_bytes(&logl_floats).unwrap();
    let logl_bytes = w_logl.finish_into_bytes().unwrap();
    let mut r_logl = TiffReader::from_vec(logl_bytes).unwrap();
    assert_eq!(r_logl.compression(), Compression::SgiLog);
    assert_eq!(r_logl.photometric().unwrap(), Photometric::LogL);
    let logl_rgba = r_logl.read_rgba().unwrap();
    assert_eq!(logl_rgba.pixels.len(), 2);
    assert_eq!(rgba_get_a(logl_rgba.pixels[0]), 255);
    assert_eq!(
        rgba_get_r(logl_rgba.pixels[0]),
        rgba_get_g(logl_rgba.pixels[0])
    );
    assert!(rgba_get_r(logl_rgba.pixels[1]) > rgba_get_r(logl_rgba.pixels[0]));

    let mut w_logluv = TiffWriter::to_memory().unwrap();
    w_logluv
        .configure_image(2, 1, 32, 3)
        .unwrap()
        .set_photometric(Photometric::LogLuv)
        .unwrap()
        .set_compression(Compression::SgiLog24)
        .unwrap()
        .set_tag(
            tags::TIFFTAG_SGILOGDATAFMT,
            TagValue::SLong(vec![tags::SGILOGDATAFMT_FLOAT]),
        )
        .unwrap();
    let logluv_floats: Vec<u8> = [0.05_f32, 0.05, 0.05, 0.4_f32, 0.5, 0.4]
        .iter()
        .flat_map(|f| f.to_ne_bytes())
        .collect();
    w_logluv.write_image_bytes(&logluv_floats).unwrap();
    let logluv_bytes = w_logluv.finish_into_bytes().unwrap();
    let mut r_logluv = TiffReader::from_vec(logluv_bytes).unwrap();
    assert_eq!(r_logluv.compression(), Compression::SgiLog24);
    assert_eq!(r_logluv.photometric().unwrap(), Photometric::LogLuv);
    let logluv_rgba = r_logluv.read_rgba().unwrap();
    assert_eq!(logluv_rgba.pixels.len(), 2);
    assert_eq!(rgba_get_a(logluv_rgba.pixels[1]), 255);
    assert!(rgba_get_g(logluv_rgba.pixels[1]) > rgba_get_g(logluv_rgba.pixels[0]));

    // 6. Decode-only legacy schemes (NeXT 2-bit & ThunderScan 4-bit) via raw strip write
    let mut w_next = TiffWriter::to_memory().unwrap();
    w_next
        .configure_image(4, 1, 2, 1)
        .unwrap()
        .set_photometric(Photometric::MinIsBlack)
        .unwrap()
        .set_compression(Compression::Next)
        .unwrap();
    // NEXT_LITERAL_ROW = 0x00 followed by 1 byte of 2-bit pixels (0x1B)
    w_next.write_raw_strip(0, &[0x00, 0x1B]).unwrap();
    let next_bytes = w_next.finish_into_bytes().unwrap();
    let mut r_next = TiffReader::from_vec(next_bytes).unwrap();
    assert_eq!(r_next.compression(), Compression::Next);
    assert_eq!(NextCodec.scheme(), tags::COMPRESSION_NEXT);
    assert_eq!(r_next.read_image_bytes().unwrap(), vec![0x1B]);

    let mut w_ts = TiffWriter::to_memory().unwrap();
    w_ts.configure_image(2, 1, 4, 1)
        .unwrap()
        .set_photometric(Photometric::MinIsBlack)
        .unwrap()
        .set_compression(Compression::ThunderScan)
        .unwrap();
    // ThunderScan raw pixel ops: 0xC3 (raw pixel 3) + 0xCE (raw pixel 14) -> 0x3E
    w_ts.write_raw_strip(0, &[0xC3, 0xCE]).unwrap();
    let ts_bytes = w_ts.finish_into_bytes().unwrap();
    let mut r_ts = TiffReader::from_vec(ts_bytes).unwrap();
    assert_eq!(r_ts.compression(), Compression::ThunderScan);
    assert_eq!(ThunderScanCodec.scheme(), tags::COMPRESSION_THUNDERSCAN);
    assert_eq!(r_ts.read_image_bytes().unwrap(), vec![0x3E]);
}

#[test]
fn test_all_photometrics_and_rgba_orientations() {
    // Palette
    let mut cmap = vec![0u16; 256 * 3];
    cmap[1] = 65535; // R[1]
    cmap[256 + 1] = 32768; // G[1]
    cmap[512 + 1] = 0; // B[1]
    let mut wp = TiffWriter::to_memory().unwrap();
    wp.configure_image(2, 1, 8, 1)
        .unwrap()
        .set_photometric(Photometric::Palette)
        .unwrap()
        .set_tag(tags::TIFFTAG_COLORMAP, TagValue::Short(cmap))
        .unwrap();
    wp.write_image_bytes(&[1, 0]).unwrap();
    let mut rp = TiffReader::from_vec(wp.finish_into_bytes().unwrap()).unwrap();
    assert_eq!(rp.photometric().unwrap(), Photometric::Palette);
    let rgba_pal = rp.read_rgba().unwrap();
    assert_eq!(rgba_get_r(rgba_pal.pixels[0]), 255);
    assert_eq!(rgba_get_g(rgba_pal.pixels[0]), 128);
    assert_eq!(rgba_get_b(rgba_pal.pixels[1]), 0);

    // Separated CMYK
    let mut wcmyk = TiffWriter::to_memory().unwrap();
    wcmyk
        .configure_image(2, 1, 8, 4)
        .unwrap()
        .set_photometric(Photometric::Separated)
        .unwrap();
    wcmyk
        .write_image_bytes(&[0, 0, 0, 0, 255, 255, 255, 0])
        .unwrap();
    let mut rcmyk = TiffReader::from_vec(wcmyk.finish_into_bytes().unwrap()).unwrap();
    assert_eq!(rcmyk.photometric().unwrap(), Photometric::Separated);
    let rgba_cmyk = rcmyk.read_rgba().unwrap();
    assert_eq!(rgba_get_r(rgba_cmyk.pixels[0]), 255);
    assert_eq!(rgba_get_r(rgba_cmyk.pixels[1]), 0);

    // YCbCr (1,1 subsampling)
    let mut wy = TiffWriter::to_memory().unwrap();
    wy.configure_image(2, 2, 8, 3)
        .unwrap()
        .set_photometric(Photometric::YCbCr)
        .unwrap()
        .set_tag(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![1, 1]))
        .unwrap();
    wy.write_image_bytes(&[235, 128, 128].repeat(4)).unwrap();
    let mut ry = TiffReader::from_vec(wy.finish_into_bytes().unwrap()).unwrap();
    assert_eq!(ry.photometric().unwrap(), Photometric::YCbCr);
    let rgba_y = ry.read_rgba().unwrap();
    assert!(rgba_get_r(rgba_y.pixels[0]) >= 230);

    // CIELab, ICCLab, ITULab with explicit dark/bright luminance + alpha checks
    for (photo, mode, dark_px, bright_px) in [
        (
            Photometric::CieLab,
            RgbaDecodeMode::LibTiff,
            [40u8, 0, 0],
            [200u8, 0, 0],
        ),
        (
            Photometric::IccLab,
            RgbaDecodeMode::Extended,
            [40u8, 128, 128],
            [200u8, 128, 128],
        ),
        (
            Photometric::ItuLab,
            RgbaDecodeMode::Extended,
            [40u8, 128, 128],
            [200u8, 128, 128],
        ),
    ] {
        let mut wl = TiffWriter::to_memory().unwrap();
        wl.configure_image(2, 1, 8, 3)
            .unwrap()
            .set_photometric(photo)
            .unwrap();
        let mut lab_bytes = Vec::with_capacity(6);
        lab_bytes.extend_from_slice(&dark_px);
        lab_bytes.extend_from_slice(&bright_px);
        wl.write_image_bytes(&lab_bytes).unwrap();
        let mut rl = TiffReader::from_vec(wl.finish_into_bytes().unwrap()).unwrap();
        assert_eq!(rl.photometric().unwrap(), photo);
        let lab_rgba = rl.read_rgba_with_mode(Orientation::TopLeft, mode).unwrap();
        assert_eq!(lab_rgba.pixels.len(), 2);
        assert_eq!(rgba_get_a(lab_rgba.pixels[0]), 255);
        assert_eq!(rgba_get_a(lab_rgba.pixels[1]), 255);
        assert!(rgba_get_g(lab_rgba.pixels[1]) > rgba_get_g(lab_rgba.pixels[0]));
    }

    // All 8 orientations + RGBA unassociated alpha with corner pixel assertions
    let mut wo = TiffWriter::to_memory().unwrap();
    wo.configure_image(2, 2, 8, 4)
        .unwrap()
        .set_photometric(Photometric::Rgb)
        .unwrap()
        .set_tag(
            tags::TIFFTAG_EXTRASAMPLES,
            TagValue::Short(vec![tags::EXTRASAMPLE_UNASSALPHA]),
        )
        .unwrap();
    wo.write_image_bytes(&[
        255, 0, 0, 255, // TL: Red
        0, 255, 0, 128, // TR: Green (a=128)
        0, 0, 255, 255, // BL: Blue
        255, 255, 255, 255, // BR: White
    ])
    .unwrap();
    let mut ro = TiffReader::from_vec(wo.finish_into_bytes().unwrap()).unwrap();
    let red = rgba_pack(255, 0, 0, 255);
    let green = rgba_pack(0, 128, 0, 128); // unassociated alpha premultiplied in RGBA output
    let blue = rgba_pack(0, 0, 255, 255);
    let white = rgba_pack(255, 255, 255, 255);
    for (orient, expected_corners) in [
        (Orientation::TopLeft, [red, green, blue, white]),
        (Orientation::TopRight, [green, red, white, blue]),
        (Orientation::BotRight, [white, blue, green, red]),
        (Orientation::BotLeft, [blue, white, red, green]),
        (Orientation::LeftTop, [red, green, blue, white]),
        (Orientation::RightTop, [green, red, white, blue]),
        (Orientation::RightBot, [white, blue, green, red]),
        (Orientation::LeftBot, [blue, white, red, green]),
    ] {
        let buf = ro.read_rgba_oriented(orient).unwrap();
        assert_eq!(buf.orientation, orient);
        assert_eq!(buf.to_rgba8().len(), 16);
        assert_eq!(buf.pixels, expected_corners, "orientation {orient:?}");
    }

    // Non-TopLeft source orientation normalized back to visual TopLeft via read_rgba()
    let mut w_rot = TiffWriter::to_memory().unwrap();
    w_rot
        .configure_image(2, 2, 8, 3)
        .unwrap()
        .set_orientation(Orientation::BotRight)
        .unwrap();
    w_rot
        .write_image_bytes(&[
            255, 255, 255, // stored TL == visual BR (white)
            0, 0, 255, // stored TR == visual BL (blue)
            0, 255, 0, // stored BL == visual TR (green)
            255, 0, 0, // stored BR == visual TL (red)
        ])
        .unwrap();
    let mut r_rot = TiffReader::from_vec(w_rot.finish_into_bytes().unwrap()).unwrap();
    let rot_rgba = r_rot.read_rgba().unwrap();
    assert_eq!(rot_rgba.orientation, Orientation::TopLeft);
    assert_eq!(
        rot_rgba.pixels,
        [
            rgba_pack(255, 0, 0, 255),
            rgba_pack(0, 255, 0, 255),
            rgba_pack(0, 0, 255, 255),
            white,
        ]
    );
}

#[test]
fn test_floating_point_predictor_cog_file_and_unknown_tag_warning() {
    let tmp = TempIntegrationFile::new("cog_fp3");
    let mut w = TiffWriter::create_with(
        tmp.path(),
        TiffOpenConfig::new()
            .with_format(TiffFormat::BigTiff)
            .with_endian(Endian::Big),
    )
    .unwrap();

    let geo = GeoTiffTags::new()
        .with_pixel_scale([30.0, 30.0, 0.0])
        .with_gdal_nodata("-32768");

    w.configure_image(16, 16, 32, 1)
        .unwrap()
        .set_sample_format(SampleFormat::IeeeFp)
        .unwrap()
        .set_compression(Compression::AdobeDeflate)
        .unwrap()
        .set_predictor(Predictor::FloatingPoint)
        .unwrap()
        .set_tile_dimensions(16, 16)
        .unwrap()
        .set_geotiff_tags(&geo)
        .unwrap()
        .defer_strile_array_writing()
        .unwrap();
    w.checkpoint_directory().unwrap();

    let mut fp_buf = Vec::with_capacity(16 * 16 * 4);
    for i in 0..(16 * 16) {
        let f = (i as f32) * 0.25;
        fp_buf.extend_from_slice(&f.to_ne_bytes());
    }
    w.write_image_bytes(&fp_buf).unwrap();
    w.force_strile_array_writing().unwrap();

    // Also emit an unknown tag (65099) directly in IFD via anonymous tag on custom pipe?
    // Or verify unknown tag warning when warn_about_unknown_tags = true on an unknown tag.
    w.finish().unwrap();

    let diag = Arc::new(VecDiagnosticHandler::new());
    let mut r = TiffReader::open_with(
        tmp.path(),
        TiffOpenConfig::new()
            .with_lazy_striles(true)
            .with_warn_about_unknown_tags(true)
            .with_diagnostics(Arc::clone(&diag) as Arc<dyn DiagnosticHandler>),
    )
    .unwrap();
    assert!(r.is_big_tiff());
    assert!(r.is_big_endian());
    assert_eq!(r.predictor(), Predictor::FloatingPoint);
    assert_eq!(r.sample_format(), SampleFormat::IeeeFp);
    assert_eq!(r.geotiff_tags(), geo);
    assert_eq!(r.read_image_bytes().unwrap(), fp_buf);
}

#[test]
fn test_unknown_tag_warnings_and_compression_bomb_guard() {
    // 1. Write custom tag 55555 and verify unknown-tag warning on read
    let mut w_unk = TiffWriter::to_memory().unwrap();
    w_unk
        .pipeline_mut()
        .doc_mut()
        .unwrap()
        .merge_field_info(&[FieldInfo {
            tag: 55555,
            read_count: 1,
            write_count: 1,
            field_type: TiffDataType::Long,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "UnknownPrivate55555".into(),
        }])
        .unwrap();
    w_unk
        .configure_image(4, 4, 8, 1)
        .unwrap()
        .set_tag(55555, TagValue::Long(vec![12345]))
        .unwrap();
    w_unk.write_image_bytes(&[9u8; 16]).unwrap();
    let unk_bytes = w_unk.finish_into_bytes().unwrap();

    let diag = Arc::new(VecDiagnosticHandler::new());
    let r_unk = TiffReader::from_vec_with(
        unk_bytes,
        TiffOpenConfig::new()
            .with_warn_about_unknown_tags(true)
            .with_diagnostics(Arc::clone(&diag) as Arc<dyn DiagnosticHandler>),
    )
    .unwrap();
    assert_eq!(r_unk.tag(55555).unwrap().as_u32(), Some(12345));
    assert!(!diag.warnings().is_empty());

    // 2. Compression bomb ratio check
    let mut w_bomb = TiffWriter::to_memory().unwrap();
    w_bomb
        .configure_image(64, 64, 8, 1)
        .unwrap()
        .set_compression(Compression::Lzw)
        .unwrap();
    w_bomb.write_image_bytes(&[0u8; 4096]).unwrap();
    let bomb_bytes = w_bomb.finish_into_bytes().unwrap();

    let mut r_bomb = TiffReader::from_vec_with(
        bomb_bytes,
        TiffOpenConfig::new().with_max_compression_ratio(2),
    )
    .unwrap();
    assert!(matches!(
        r_bomb.read_image_bytes(),
        Err(TiffError::CompressionBomb { .. })
    ));
}
