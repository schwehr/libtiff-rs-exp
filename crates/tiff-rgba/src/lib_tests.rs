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

//! Unit, edge-case, extended-format, and error-path tests for `tiff-rgba`.

use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use tiff_codecs::{CodecRegistry, TiffPipeline};
use tiff_core::alloc::OpenOptions;
use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::tags;
use tiff_io::stream::DiagnosticHandler;
use tiff_io::{MemoryIo, TagValue, TiffIo};

use super::*;
use crate::types::RgbaImageMeta;

#[derive(Clone)]
struct SharedMemIo(Arc<Mutex<MemoryIo>>);

impl SharedMemIo {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(MemoryIo::new("unit.tif"))))
    }

    fn to_vec(&self) -> Vec<u8> {
        self.0.lock().unwrap().as_slice().to_vec()
    }
}

impl TiffIo for SharedMemIo {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        self.0.lock().unwrap().read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
        self.0.lock().unwrap().write_at(offset, buf)
    }

    fn size(&mut self) -> TiffResult<u64> {
        self.0.lock().unwrap().size()
    }

    fn flush(&mut self) -> TiffResult<()> {
        self.0.lock().unwrap().flush()
    }

    fn seek_end(&mut self) -> TiffResult<u64> {
        self.0.lock().unwrap().seek_end()
    }
}

#[derive(Default)]
struct CaptureDiag(Mutex<Vec<String>>);

impl DiagnosticHandler for CaptureDiag {
    fn emit(&self, diag: &Diagnostic) {
        self.0
            .lock()
            .unwrap()
            .push(format!("{}: {}", diag.module, diag.fmt));
    }
}

fn open_bytes(bytes: Vec<u8>) -> TiffPipeline {
    let io = MemoryIo::read_only(bytes, "test.tif");
    TiffPipeline::open(Box::new(io), "r").unwrap()
}

fn open_bytes_with_opts(bytes: Vec<u8>, opts: OpenOptions) -> (TiffPipeline, Arc<CaptureDiag>) {
    let diag = Arc::new(CaptureDiag::default());
    let io = MemoryIo::read_only(bytes, "test_opts.tif");
    let pipe = TiffPipeline::open_with_options(
        Box::new(io),
        "r",
        opts,
        diag.clone(),
        CodecRegistry::new(),
    )
    .unwrap();
    (pipe, diag)
}

fn build_doc<F>(build: F) -> Vec<u8>
where
    F: FnOnce(&mut TiffPipeline),
{
    let mem = SharedMemIo::new();
    {
        let mut p = TiffPipeline::create(Box::new(mem.clone()), "wl").unwrap();
        build(&mut p);
        p.write_directory().unwrap();
        p.flush().unwrap();
    }
    mem.to_vec()
}

#[allow(clippy::too_many_arguments)]
fn set_base_stripped(
    p: &mut TiffPipeline,
    w: u32,
    h: u32,
    bps: u16,
    spp: u16,
    photo: u16,
    planar: u16,
    rps: u32,
) {
    p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w]))
        .unwrap();
    p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h]))
        .unwrap();
    p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![bps]))
        .unwrap();
    p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![spp]))
        .unwrap();
    p.set_field(tags::TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![photo]))
        .unwrap();
    p.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![planar]))
        .unwrap();
    p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_NONE]))
        .unwrap();
    p.set_field(tags::TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![rps]))
        .unwrap();
}

#[test]
fn test_rgba_version() {
    assert_eq!(rgba_version(), "4.7.2");
}

#[test]
fn test_types_orientation_alpha_pack_and_luts() {
    for raw in 1u16..=8 {
        let o = Orientation::from_u16(raw).unwrap();
        assert_eq!(o.as_u16(), raw);
        assert_eq!(o.is_transposed(), raw >= 5);
        assert_eq!(o.is_bottom(), matches!(raw, 3 | 4 | 7 | 8));
        assert_eq!(o.is_right(), matches!(raw, 2 | 3 | 6 | 7));
        let flip = o.flip_to(Orientation::BotLeft);
        let expected_bits =
            (u8::from(o.is_bottom() != Orientation::BotLeft.is_bottom()) * FLIP_VERTICALLY)
                | (u8::from(o.is_right() != Orientation::BotLeft.is_right()) * FLIP_HORIZONTALLY);
        assert_eq!(flip.bits(), expected_bits);
    }
    assert!(Orientation::from_u16(0).is_none());
    assert!(Orientation::from_u16(9).is_none());

    assert_eq!(AlphaKind::from_extra_sample(0), AlphaKind::None);
    assert_eq!(AlphaKind::from_extra_sample(1), AlphaKind::Associated);
    assert_eq!(AlphaKind::from_extra_sample(2), AlphaKind::Unassociated);
    assert_eq!(AlphaKind::from_extra_sample(99), AlphaKind::None);
    assert_eq!(AlphaKind::Associated.as_u16(), 1);

    let px = tiff_pack(0x11, 0x22, 0x33, 0x44);
    assert_eq!(px, rgba_pack(0x11, 0x22, 0x33, 0x44));
    assert_eq!(rgba_get_r(px), 0x11);
    assert_eq!(rgba_get_g(px), 0x22);
    assert_eq!(rgba_get_b(px), 0x33);
    assert_eq!(rgba_get_a(px), 0x44);

    let ua = build_ua_to_aa_lut();
    assert_eq!(ua[0], 0);
    assert_eq!(ua[255], 0);
    assert_eq!(ua[255 * 256 + 200], 200);
    assert_eq!(ua[128 * 256 + 255], 128);

    let b16 = build_bitdepth_16_to_8_lut();
    assert_eq!(b16[0], 0);
    assert_eq!(b16[32767], 127);
    assert_eq!(b16[32768], 128);
    assert_eq!(b16[65535], 255);

    let (m1, bw1) = build_bw_maps(1, tags::PHOTOMETRIC_MINISWHITE);
    assert_eq!(m1, vec![255, 0]);
    assert_eq!(bw1.as_ref().unwrap()[0], rgba_pack(255, 255, 255, 255));
    let (m8, bw8) = build_bw_maps(8, tags::PHOTOMETRIC_MINISBLACK);
    assert_eq!(m8[42], 42);
    assert_eq!(bw8.as_ref().unwrap()[42], rgba_pack(42, 42, 42, 255));

    let (r8, g8, b8, pal8) = build_palette_maps(8, &[0x1200; 256], &[0x3400; 256], &[0x5600; 256]);
    assert_eq!((r8[0], g8[0], b8[0]), (0x12, 0x34, 0x56));
    assert!(pal8.is_some());
    let (_, _, _, pal16) = build_palette_maps(16, &[0; 4], &[0; 4], &[0; 4]);
    assert!(pal16.is_none());
}

#[test]
fn test_validation_error_paths_and_extended_mode() {
    // Missing Photometric: spp=1 falls back to MINISBLACK (OK); spp=2 with color_channels=2 fails
    {
        let mut p = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
        assert!(rgba_image_ok(&p).is_ok());

        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![2])).unwrap();
        assert!(rgba_image_ok(&p).is_err());

        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![0])).unwrap();
        assert!(rgba_image_ok(&p).is_err());
    }

    // Zero ImageWidth / RowsPerStrip / TileLength checked on live configured pipelines
    {
        let mut p = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
        set_base_stripped(&mut p, 0, 4, 8, 1, tags::PHOTOMETRIC_MINISBLACK, 1, 4);
        assert!(rgba_image_ok(&p).is_err());
    }

    // Unsupported compression
    let bad_comp = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 1, tags::PHOTOMETRIC_MINISBLACK, 1, 4);
        p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![999])).unwrap();
        p.write_raw_strip(0, &[0u8; 16]).unwrap();
    });
    assert!(rgba_image_ok(&open_bytes(bad_comp)).is_err());

    // Zero RowsPerStrip & Zero TileLength checks
    {
        let mut p = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
        set_base_stripped(&mut p, 4, 4, 8, 1, tags::PHOTOMETRIC_MINISBLACK, 1, 0);
        assert!(rgba_image_ok(&p).is_err());
    }

    {
        let mut p = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
        p.set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![0])).unwrap();
        p.set_field(tags::TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![tags::PHOTOMETRIC_RGB])).unwrap();
        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
        p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        p.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![1])).unwrap();
        assert!(rgba_image_ok(&p).is_err());
    }

    // 24-bit rejected even in Extended; 32-bit Void/Complex rejected in Extended; 16-bit ComplexInt accepted
    for (bps, sf) in [
        (24u16, tags::SAMPLEFORMAT_UINT),
        (32, tags::SAMPLEFORMAT_VOID),
        (32, tags::SAMPLEFORMAT_COMPLEXINT),
        (32, tags::SAMPLEFORMAT_COMPLEXIEEEFP),
    ] {
        let bad = build_doc(|p| {
            set_base_stripped(p, 4, 4, bps, 1, tags::PHOTOMETRIC_MINISBLACK, 1, 4);
            p.set_field(tags::TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![sf])).unwrap();
            p.write_raw_strip(0, &vec![0u8; 4 * 4 * (bps as usize / 8)]).unwrap();
        });
        assert!(rgba_image_ok_with_mode(&open_bytes(bad), RgbaDecodeMode::Extended).is_err());
    }
    for sf in [tags::SAMPLEFORMAT_COMPLEXINT, tags::SAMPLEFORMAT_COMPLEXIEEEFP] {
        let ok16 = build_doc(|p| {
            set_base_stripped(p, 4, 4, 16, 1, tags::PHOTOMETRIC_MINISBLACK, 1, 4);
            p.set_field(tags::TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![sf])).unwrap();
            p.write_raw_strip(0, &[0u8; 32]).unwrap();
        });
        assert!(rgba_image_ok(&open_bytes(ok16)).is_ok());
    }

    // PlanarConfiguration invalid (3)
    let bad_planar = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 1, tags::PHOTOMETRIC_MINISBLACK, 3, 4);
        p.write_raw_strip(0, &[0u8; 16]).unwrap();
    });
    assert!(rgba_image_ok(&open_bytes(bad_planar)).is_err());

    // Gray contig spp=2 bps=4 rejected
    let bad_gray = build_doc(|p| {
        set_base_stripped(p, 4, 4, 4, 2, tags::PHOTOMETRIC_MINISBLACK, 1, 4);
        p.write_raw_strip(0, &[0u8; 16]).unwrap();
    });
    assert!(rgba_image_ok(&open_bytes(bad_gray)).is_err());

    // YCbCr validation errors
    let bad_ycbcr_spp = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 4, tags::PHOTOMETRIC_YCBCR, 1, 4);
        p.write_raw_strip(0, &[0u8; 64]).unwrap();
    });
    assert!(rgba_image_ok(&open_bytes(bad_ycbcr_spp)).is_err());

    let bad_ycbcr_small = build_doc(|p| {
        set_base_stripped(p, 2, 2, 8, 3, tags::PHOTOMETRIC_YCBCR, 1, 2);
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![4, 2])).unwrap();
        p.write_raw_strip(0, &[0u8; 20]).unwrap();
    });
    // Moved after JPEG->RGB override: Begin rejects raw YCbCr subsampling larger than dims
    assert!(RgbaImage::begin(&mut open_bytes(bad_ycbcr_small), false).is_err());

    let ycbcr_16 = build_doc(|p| {
        set_base_stripped(p, 4, 4, 16, 3, tags::PHOTOMETRIC_YCBCR, 1, 4);
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![1, 1])).unwrap();
        p.write_raw_strip(0, &[0u8; 4 * 4 * 6]).unwrap();
    });
    assert!(RgbaImage::begin(&mut open_bytes(ycbcr_16), false).is_err());

    let ycbcr_sep_sub = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 3, tags::PHOTOMETRIC_YCBCR, 2, 4);
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2])).unwrap();
        p.write_raw_strip(0, &[0u8; 16]).unwrap();
        p.write_raw_strip(1, &[0u8; 4]).unwrap();
        p.write_raw_strip(2, &[0u8; 4]).unwrap();
    });
    assert!(RgbaImage::begin(&mut open_bytes(ycbcr_sep_sub.clone()), false).is_err());
    assert!(RgbaImage::begin_with_mode(&mut open_bytes(ycbcr_sep_sub), false, RgbaDecodeMode::Extended).is_ok());

    // RGB validation errors
    let bad_rgb_spp = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 2, tags::PHOTOMETRIC_RGB, 1, 4);
        p.write_raw_strip(0, &[0u8; 32]).unwrap();
    });
    assert!(rgba_image_ok(&open_bytes(bad_rgb_spp)).is_err());

    let rgb_4bit = build_doc(|p| {
        set_base_stripped(p, 4, 4, 4, 3, tags::PHOTOMETRIC_RGB, 1, 4);
        p.write_raw_strip(0, &[0u8; 24]).unwrap();
    });
    assert!(RgbaImage::begin(&mut open_bytes(rgb_4bit.clone()), false).is_err());
    assert!(RgbaImage::begin_with_mode(&mut open_bytes(rgb_4bit), false, RgbaDecodeMode::Extended).is_ok());

    // Palette validation errors
    let pal_spp2_4bit = build_doc(|p| {
        set_base_stripped(p, 4, 4, 4, 2, tags::PHOTOMETRIC_PALETTE, 1, 4);
        p.write_raw_strip(0, &[0u8; 16]).unwrap();
    });
    assert!(rgba_image_ok(&open_bytes(pal_spp2_4bit)).is_err());

    let pal_32 = build_doc(|p| {
        set_base_stripped(p, 4, 4, 32, 1, tags::PHOTOMETRIC_PALETTE, 1, 4);
        p.write_raw_strip(0, &[0u8; 64]).unwrap();
    });
    assert!(rgba_image_ok_with_mode(&open_bytes(pal_32), RgbaDecodeMode::Extended).is_err());

    // PLANARCONFIG_SEPARATE with spp=1 coerces to contig, whereas spp=2 Palette separate fails Begin
    let pal_sep1 = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 1, tags::PHOTOMETRIC_PALETTE, 2, 4);
        p.set_field(tags::TIFFTAG_COLORMAP, TagValue::Short(vec![0u16; 256 * 3])).unwrap();
        p.write_raw_strip(0, &[0u8; 16]).unwrap();
    });
    let mut p_sep1 = open_bytes(pal_sep1);
    let img_sep1 = RgbaImage::begin(&mut p_sep1, false).unwrap();
    assert!(img_sep1.meta().is_contig);
    img_sep1.end(&mut p_sep1);

    let pal_sep2 = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 2, tags::PHOTOMETRIC_PALETTE, 2, 4);
        p.set_field(tags::TIFFTAG_COLORMAP, TagValue::Short(vec![0u16; 256 * 3])).unwrap();
        p.write_raw_strip(0, &[0u8; 16]).unwrap();
        p.write_raw_strip(1, &[0u8; 16]).unwrap();
    });
    assert!(RgbaImage::begin(&mut open_bytes(pal_sep2), false).is_err());

    // Separated CMYK validation errors
    let bad_ink = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 4, tags::PHOTOMETRIC_SEPARATED, 1, 4);
        p.set_field(tags::TIFFTAG_INKSET, TagValue::Short(vec![2])).unwrap();
        p.write_raw_strip(0, &[0u8; 64]).unwrap();
    });
    assert!(rgba_image_ok(&open_bytes(bad_ink)).is_err());

    let bad_cmyk_spp = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 3, tags::PHOTOMETRIC_SEPARATED, 1, 4);
        p.write_raw_strip(0, &[0u8; 48]).unwrap();
    });
    assert!(rgba_image_ok(&open_bytes(bad_cmyk_spp)).is_err());

    let cmyk_16 = build_doc(|p| {
        set_base_stripped(p, 4, 4, 16, 4, tags::PHOTOMETRIC_SEPARATED, 1, 4);
        p.write_raw_strip(0, &[0u8; 4 * 4 * 8]).unwrap();
    });
    assert!(RgbaImage::begin(&mut open_bytes(cmyk_16.clone()), false).is_err());
    assert!(RgbaImage::begin_with_mode(&mut open_bytes(cmyk_16), false, RgbaDecodeMode::Extended).is_ok());

    let cmyk_sep5 = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 5, tags::PHOTOMETRIC_SEPARATED, 2, 4);
        for s in 0..5u32 {
            p.write_raw_strip(s, &[0u8; 16]).unwrap();
        }
    });
    assert!(RgbaImage::begin(&mut open_bytes(cmyk_sep5), false).is_err());

    // LogL / LogLuv / Lab errors
    let bad_logl = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 1, tags::PHOTOMETRIC_LOGL, 1, 4);
        p.write_raw_strip(0, &[0u8; 16]).unwrap();
    });
    assert!(rgba_image_ok(&open_bytes(bad_logl)).is_err());

    let bad_logluv = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 3, tags::PHOTOMETRIC_LOGLUV, 1, 4);
        p.write_raw_strip(0, &[0u8; 48]).unwrap();
    });
    assert!(rgba_image_ok(&open_bytes(bad_logluv)).is_err());

    {
        let mut p = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
        p.set_field(tags::TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![tags::PHOTOMETRIC_LOGLUV])).unwrap();
        p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_SGILOG])).unwrap();
        p.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![2])).unwrap();
        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
        p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![4])).unwrap();
        assert!(rgba_image_ok(&p).is_err());
    }

    let bad_lab_spp = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 4, tags::PHOTOMETRIC_CIELAB, 1, 4);
        p.write_raw_strip(0, &[0u8; 64]).unwrap();
    });
    assert!(rgba_image_ok(&open_bytes(bad_lab_spp)).is_err());

    let bad_icclab_spp = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 4, tags::PHOTOMETRIC_ICCLAB, 1, 4);
        p.write_raw_strip(0, &[0u8; 64]).unwrap();
    });
    assert!(rgba_image_ok_with_mode(&open_bytes(bad_icclab_spp), RgbaDecodeMode::Extended).is_err());

    let lab_sep = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 3, tags::PHOTOMETRIC_CIELAB, 2, 4);
        for s in 0..3u32 {
            p.write_raw_strip(s, &[0u8; 16]).unwrap();
        }
    });
    assert!(RgbaImage::begin(&mut open_bytes(lab_sep.clone()), false).is_err());
    assert!(RgbaImage::begin_with_mode(&mut open_bytes(lab_sep), false, RgbaDecodeMode::Extended).is_ok());

    // Unknown orientation diagnostic with valid WhitePoint, plus invalid WhitePoint failing Begin
    let odd_tags = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 3, tags::PHOTOMETRIC_CIELAB, 1, 4);
        p.set_field(tags::TIFFTAG_ORIENTATION, TagValue::Short(vec![99])).unwrap();
        p.set_field(
            tags::TIFFTAG_WHITEPOINT,
            TagValue::Rational(vec![(3127, 10000), (3290, 10000)]),
        )
        .unwrap();
        p.write_encoded_strip(0, &[128u8; 48]).unwrap();
    });
    let (mut pipe_diag, diag) = open_bytes_with_opts(odd_tags, OpenOptions::default());
    let img = RgbaImage::begin(&mut pipe_diag, false).unwrap();
    assert_eq!(img.meta().orientation, Orientation::TopLeft);
    assert!(!diag.0.lock().unwrap().is_empty());
    img.end(&mut pipe_diag);

    for bad_wp in [
        TagValue::Rational(vec![(1, 0), (0, 1)]),
        TagValue::Float(vec![0.3, 0.0]),
        TagValue::Float(vec![f32::NAN, 0.3]),
        TagValue::Float(vec![0.3, -0.1]),
    ] {
        let wp_bad = build_doc(|p| {
            set_base_stripped(p, 4, 4, 8, 3, tags::PHOTOMETRIC_CIELAB, 1, 4);
            p.set_field(tags::TIFFTAG_WHITEPOINT, bad_wp).unwrap();
            p.write_encoded_strip(0, &[128u8; 48]).unwrap();
        });
        assert!(RgbaImage::begin(&mut open_bytes(wp_bad), false).is_err());
    }

    // Missing ColorMap fails Begin on both 1-bit (LibTiff) and 16-bit palette (Extended)
    let pal1_nocmap = build_doc(|p| {
        set_base_stripped(p, 8, 2, 1, 1, tags::PHOTOMETRIC_PALETTE, 1, 2);
        p.write_encoded_strip(0, &[0xAAu8, 0x55u8]).unwrap();
    });
    assert!(RgbaImage::begin(&mut open_bytes(pal1_nocmap), false).is_err());

    let pal16_nocmap = build_doc(|p| {
        set_base_stripped(p, 2, 2, 16, 1, tags::PHOTOMETRIC_PALETTE, 1, 2);
        let mut d = Vec::new();
        for v in [0u16, 65535, 32768, 1000] {
            d.extend_from_slice(&v.to_ne_bytes());
        }
        p.write_encoded_strip(0, &d).unwrap();
    });
    assert!(
        RgbaImage::begin_with_mode(&mut open_bytes(pal16_nocmap), false, RgbaDecodeMode::Extended)
            .is_err()
    );
}

#[test]
fn test_extended_formats_32bit_subbyte_rgb_16bit_cmyk_icclab_itulab_ycbcr_sep() {
    // 1. 32-bit float, int, uint RGB & Gray (contig & separate, with Unassociated alpha)
    for (sf, planar) in [
        (tags::SAMPLEFORMAT_IEEEFP, tags::PLANARCONFIG_CONTIG),
        (tags::SAMPLEFORMAT_IEEEFP, tags::PLANARCONFIG_SEPARATE),
        (tags::SAMPLEFORMAT_INT, tags::PLANARCONFIG_CONTIG),
        (tags::SAMPLEFORMAT_UINT, tags::PLANARCONFIG_SEPARATE),
    ] {
        let bytes = build_doc(|p| {
            set_base_stripped(p, 2, 2, 32, 4, tags::PHOTOMETRIC_RGB, planar, 2);
            p.set_field(tags::TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![sf])).unwrap();
            p.set_field(
                tags::TIFFTAG_EXTRASAMPLES,
                TagValue::Short(vec![tags::EXTRASAMPLE_UNASSALPHA]),
            )
            .unwrap();
            if planar == tags::PLANARCONFIG_CONTIG {
                let mut d = Vec::new();
                for i in 0..16u32 {
                    match sf {
                        tags::SAMPLEFORMAT_IEEEFP => {
                            let val = if i == 0 {
                                f32::NAN
                            } else if i % 4 == 3 {
                                0.5
                            } else {
                                (i as f32) / 15.0
                            };
                            d.extend_from_slice(&val.to_ne_bytes());
                        }
                        tags::SAMPLEFORMAT_INT => {
                            let val: i32 = (i as i32) * 100_000_000 - 400_000_000;
                            d.extend_from_slice(&val.to_ne_bytes());
                        }
                        _ => {
                            d.extend_from_slice(&(i * 250_000_000u32).to_ne_bytes());
                        }
                    }
                }
                p.write_encoded_strip(0, &d).unwrap();
            } else {
                for ch in 0..4u32 {
                    let mut d = Vec::new();
                    for px in 0..4u32 {
                        match sf {
                            tags::SAMPLEFORMAT_IEEEFP => {
                                let v = if ch == 3 { 0.5f32 } else { (px + 1) as f32 * 0.2 };
                                d.extend_from_slice(&v.to_ne_bytes());
                            }
                            _ => d.extend_from_slice(&((px + ch + 1) * 0x1800_0000u32).to_ne_bytes()),
                        }
                    }
                    p.write_encoded_strip(ch, &d).unwrap();
                }
            }
        });
        let mut pipe = open_bytes(bytes);
        let mut img =
            RgbaImage::begin_with_mode(&mut pipe, true, RgbaDecodeMode::Extended).unwrap();
        let mut raster = vec![0u32; 4];
        assert!(img.get(&mut pipe, &mut raster, 2, 2).unwrap());
        if sf == tags::SAMPLEFORMAT_IEEEFP && planar == tags::PLANARCONFIG_CONTIG {
            // NaN maps to 0 in top-left source pixel (row 1 in BOTLEFT raster)
            assert_eq!(rgba_get_r(raster[2]), 0);
        }

        // 32-bit Gray MINISWHITE + alpha (with matching SampleFormat payloads & exact assertions)
        let g32 = build_doc(|p| {
            set_base_stripped(p, 2, 1, 32, 2, tags::PHOTOMETRIC_MINISWHITE, planar, 1);
            p.set_field(tags::TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![sf])).unwrap();
            p.set_field(tags::TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![tags::EXTRASAMPLE_ASSOCALPHA])).unwrap();
            if planar == 1 {
                let mut d = Vec::new();
                match sf {
                    tags::SAMPLEFORMAT_IEEEFP => {
                        for v in [0.0f32, 0.8, 1.0, 0.5] {
                            d.extend_from_slice(&v.to_ne_bytes());
                        }
                    }
                    tags::SAMPLEFORMAT_INT => {
                        for v in [i32::MIN, 0, i32::MAX, i32::MAX] {
                            d.extend_from_slice(&v.to_ne_bytes());
                        }
                    }
                    _ => {
                        for v in [0u32, 0x8000_0000, u32::MAX, u32::MAX] {
                            d.extend_from_slice(&v.to_ne_bytes());
                        }
                    }
                }
                p.write_encoded_strip(0, &d).unwrap();
            } else {
                let mut p0 = Vec::new();
                let mut p1 = Vec::new();
                match sf {
                    tags::SAMPLEFORMAT_IEEEFP => {
                        for v in [0.0f32, 1.0] {
                            p0.extend_from_slice(&v.to_ne_bytes());
                        }
                        for v in [0.5f32, 1.0] {
                            p1.extend_from_slice(&v.to_ne_bytes());
                        }
                    }
                    tags::SAMPLEFORMAT_INT => {
                        for v in [i32::MIN, i32::MAX] {
                            p0.extend_from_slice(&v.to_ne_bytes());
                        }
                        for v in [0i32, i32::MAX] {
                            p1.extend_from_slice(&v.to_ne_bytes());
                        }
                    }
                    _ => {
                        for v in [0u32, u32::MAX] {
                            p0.extend_from_slice(&v.to_ne_bytes());
                        }
                        for v in [0x8000_0000u32, 0xFFFF_FFFFu32] {
                            p1.extend_from_slice(&v.to_ne_bytes());
                        }
                    }
                }
                p.write_encoded_strip(0, &p0).unwrap();
                p.write_encoded_strip(1, &p1).unwrap();
            }
        });
        let mut gp = open_bytes(g32);
        let mut gi = RgbaImage::begin_with_mode(&mut gp, true, RgbaDecodeMode::Extended).unwrap();
        let mut gr = vec![0u32; 2];
        assert!(gi.get(&mut gp, &mut gr, 2, 1).unwrap());
        assert_eq!(rgba_get_r(gr[0]), 255);
        assert_eq!(rgba_get_r(gr[1]), 0);
        if sf == tags::SAMPLEFORMAT_IEEEFP && planar == tags::PLANARCONFIG_CONTIG {
            assert_eq!(rgba_get_a(gr[0]), 204);
            assert_eq!(rgba_get_a(gr[1]), 128);
        } else {
            assert_eq!(rgba_get_a(gr[0]), 128);
            assert_eq!(rgba_get_a(gr[1]), 255);
        }
        gi.end(&mut gp);
    }

    // 2. 2-bit and 4-bit RGB contig & separate (with alpha) + 4-bit separate Gray MINISWHITE
    for planar in [tags::PLANARCONFIG_CONTIG, tags::PLANARCONFIG_SEPARATE] {
        let rgb4 = build_doc(|p| {
            set_base_stripped(p, 3, 2, 4, 4, tags::PHOTOMETRIC_RGB, planar, 2);
            p.set_field(tags::TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![tags::EXTRASAMPLE_UNASSALPHA])).unwrap();
            if planar == 1 {
                // 3 pixels * 4 samples * 4 bits = 48 bits = 6 bytes per row
                p.write_encoded_strip(0, &[0xF0, 0xAF, 0x55, 0x33, 0x8F, 0xFF, 0xF0, 0xAF, 0x55, 0x33, 0x8F, 0xFF]).unwrap();
            } else {
                for ch in 0..4u32 {
                    p.write_encoded_strip(ch, &[0xFA, 0x50, 0x3C, 0xF0]).unwrap();
                }
            }
        });
        let mut pipe = open_bytes(rgb4);
        let mut img =
            RgbaImage::begin_with_mode(&mut pipe, true, RgbaDecodeMode::Extended).unwrap();
        let mut r = vec![0u32; 6];
        assert!(img.get(&mut pipe, &mut r, 3, 2).unwrap());
    }

    let gray4_sep = build_doc(|p| {
        set_base_stripped(p, 4, 1, 4, 2, tags::PHOTOMETRIC_MINISWHITE, tags::PLANARCONFIG_SEPARATE, 1);
        p.set_field(tags::TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![tags::EXTRASAMPLE_ASSOCALPHA])).unwrap();
        p.write_encoded_strip(0, &[0x0F, 0x5A]).unwrap();
        p.write_encoded_strip(1, &[0xFF, 0x88]).unwrap();
    });
    let mut gp = open_bytes(gray4_sep);
    let mut gi = RgbaImage::begin_with_mode(&mut gp, true, RgbaDecodeMode::Extended).unwrap();
    let mut gr = vec![0u32; 4];
    assert!(gi.get(&mut gp, &mut gr, 4, 1).unwrap());
    assert_eq!(gr[0], rgba_pack(255, 255, 255, 255));
    assert_eq!(gr[1], rgba_pack(0, 0, 0, 255));

    // 3. 16-bit CMYK contig & separate + custom DotRange + degenerate DotRange + 8-bit Extended DotRange
    for planar in [tags::PLANARCONFIG_CONTIG, tags::PLANARCONFIG_SEPARATE] {
        for dr in [[0u16, 65535], [1000, 60000], [500, 500]] {
            let cmyk16 = build_doc(|p| {
                set_base_stripped(p, 2, 1, 16, 4, tags::PHOTOMETRIC_SEPARATED, planar, 1);
                p.set_field(tags::TIFFTAG_DOTRANGE, TagValue::Short(dr.to_vec())).unwrap();
                if planar == 1 {
                    let mut d = Vec::new();
                    for v in [0u16, 10000, 20000, 500, 65535, 30000, 40000, 1000] {
                        d.extend_from_slice(&v.to_ne_bytes());
                    }
                    p.write_encoded_strip(0, &d).unwrap();
                } else {
                    for s in 0..4u32 {
                        let mut d = Vec::new();
                        d.extend_from_slice(&(s as u16 * 12000).to_ne_bytes());
                        d.extend_from_slice(&(s as u16 * 8000 + 500).to_ne_bytes());
                        p.write_encoded_strip(s, &d).unwrap();
                    }
                }
            });
            let mut p = open_bytes(cmyk16);
            let mut img =
                RgbaImage::begin_with_mode(&mut p, true, RgbaDecodeMode::Extended).unwrap();
            let mut r = vec![0u32; 2];
            assert!(img.get(&mut p, &mut r, 2, 1).unwrap());
        }
    }

    let cmyk8_dr = build_doc(|p| {
        set_base_stripped(p, 2, 1, 8, 4, tags::PHOTOMETRIC_SEPARATED, 1, 1);
        p.set_field(tags::TIFFTAG_DOTRANGE, TagValue::Short(vec![10, 240])).unwrap();
        p.write_encoded_strip(0, &[10, 125, 240, 10, 0, 255, 125, 50]).unwrap();
    });
    let mut p = open_bytes(cmyk8_dr);
    let mut img = RgbaImage::begin_with_mode(&mut p, true, RgbaDecodeMode::Extended).unwrap();
    let mut r = vec![0u32; 2];
    assert!(img.get(&mut p, &mut r, 2, 1).unwrap());
    assert_eq!(rgba_get_r(r[0]), 255);

    // 4. ICCLab & ITULab 8-bit and 16-bit (contig & separate)
    for photo in [tags::PHOTOMETRIC_ICCLAB, tags::PHOTOMETRIC_ITULAB] {
        for bps in [8u16, 16] {
            for planar in [tags::PLANARCONFIG_CONTIG, tags::PLANARCONFIG_SEPARATE] {
                let lab = build_doc(|p| {
                    set_base_stripped(p, 2, 1, bps, 3, photo, planar, 1);
                    if planar == 1 {
                        let mut d = Vec::new();
                        for v in [128u16, 128, 128, 255, 160, 100] {
                            if bps == 8 {
                                d.push(v as u8);
                            } else {
                                d.extend_from_slice(&(v << 8).to_ne_bytes());
                            }
                        }
                        p.write_encoded_strip(0, &d).unwrap();
                    } else {
                        for ch in 0..3u32 {
                            let mut d = Vec::new();
                            for px in 0..2u16 {
                                if bps == 8 {
                                    d.push(128 + px as u8 * 20);
                                } else {
                                    d.extend_from_slice(&((128 + px * 20) << 8).to_ne_bytes());
                                }
                            }
                            p.write_encoded_strip(ch, &d).unwrap();
                        }
                    }
                });
                let mut lp = open_bytes(lab);
                let mut li =
                    RgbaImage::begin_with_mode(&mut lp, true, RgbaDecodeMode::Extended).unwrap();
                let mut lr = vec![0u32; 2];
                assert!(li.get(&mut lp, &mut lr, 2, 1).unwrap());
            }
        }
    }

    // 5. Separate subsampled YCbCr [2, 2]
    let ycbcr_sep = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 3, tags::PHOTOMETRIC_YCBCR, tags::PLANARCONFIG_SEPARATE, 4);
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2])).unwrap();
        p.write_raw_strip(0, &[180u8; 16]).unwrap();
        p.write_raw_strip(1, &[128u8; 4]).unwrap();
        p.write_raw_strip(2, &[128u8; 4]).unwrap();
    });
    let mut yp = open_bytes(ycbcr_sep);
    let mut yi = RgbaImage::begin_with_mode(&mut yp, true, RgbaDecodeMode::Extended).unwrap();
    let mut yr = vec![0u32; 16];
    assert!(yi.get(&mut yp, &mut yr, 4, 4).unwrap());
    assert_eq!(yr[0], rgba_pack(180, 180, 180, 255));

    // 6. Extended 16-bit Palette with explicit ColorMap
    let mut cmap16 = vec![0u16; 65536 * 3];
    cmap16[10] = 0x1100;
    cmap16[65536 + 10] = 0x2200;
    cmap16[65536 * 2 + 10] = 0x3300;
    let pal16_ok = build_doc(|p| {
        set_base_stripped(p, 2, 1, 16, 1, tags::PHOTOMETRIC_PALETTE, 1, 1);
        p.set_field(tags::TIFFTAG_COLORMAP, TagValue::Short(cmap16)).unwrap();
        let mut d = Vec::new();
        d.extend_from_slice(&10u16.to_ne_bytes());
        d.extend_from_slice(&0u16.to_ne_bytes());
        p.write_encoded_strip(0, &d).unwrap();
    });
    let mut pp = open_bytes(pal16_ok);
    let mut pi = RgbaImage::begin_with_mode(&mut pp, true, RgbaDecodeMode::Extended).unwrap();
    let mut pr = vec![0u32; 2];
    assert!(pi.get(&mut pp, &mut pr, 2, 1).unwrap());
    assert_eq!(pr[0], rgba_pack(0x11, 0x22, 0x33, 255));
}

#[test]
fn test_engine_hooks_bounds_alloc_and_truncation_errors() {
    // 1. Accessors, unaligned subwindow col_offset=3 on 4-bit packed gray, CustomPutHook
    let packed4 = build_doc(|p| {
        set_base_stripped(p, 8, 2, 4, 1, tags::PHOTOMETRIC_MINISBLACK, 1, 2);
        p.write_encoded_strip(0, &[0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0]).unwrap();
    });
    let mut pipe = open_bytes(packed4);
    let mut img = RgbaImage::begin(&mut pipe, true).unwrap();
    img.set_col_offset(3);
    img.set_row_offset(1);
    img.set_req_orientation(Orientation::TopLeft);
    img.set_stop_on_error(false);
    assert_eq!(img.col_offset(), 3);
    assert_eq!(img.row_offset(), 1);
    assert_eq!(img.req_orientation(), Orientation::TopLeft);
    assert!(!img.stop_on_error());
    assert!(!img.is_tiled());
    assert_eq!(img.effective_photometric(), tags::PHOTOMETRIC_MINISBLACK);
    assert!(img.luts().bw_map.is_some());
    assert!(img.luts_mut().map.is_some());

    let mut seen_contig = 0usize;
    let mut sink = CustomPutHook::new(|ctx, raster, rect, src| {
        seen_contig += 1;
        match src {
            PutHookSource::Contig(cp) => put_contig_default(ctx, raster, rect, cp),
            PutHookSource::Separate(sp) => put_separate_default(ctx, raster, rect, sp),
        }
    });
    let mut sub = vec![0u32; 4];
    assert!(img.get_with_sink(&mut pipe, &mut sub, 4, 1, &mut sink).unwrap());
    assert_eq!(seen_contig, 1);
    // Row 1 pixels [3..7] from bytes [0x9A, 0xBC, 0xDE, 0xF0] -> samples [12, 13, 14, 15] -> *17
    assert_eq!(rgba_get_r(sub[0]), 12 * 17);
    assert_eq!(rgba_get_r(sub[3]), 15 * 17);

    // 2. CustomPutHook separate + error propagation for stop_on_error = true vs false
    let rgb_sep = build_doc(|p| {
        set_base_stripped(p, 4, 2, 8, 3, tags::PHOTOMETRIC_RGB, tags::PLANARCONFIG_SEPARATE, 1);
        for s in 0..6u32 {
            p.write_encoded_strip(s, &[50u8; 4]).unwrap();
        }
    });
    let mut sep_pipe = open_bytes(rgb_sep.clone());
    let mut sep_img = RgbaImage::begin(&mut sep_pipe, true).unwrap();
    let mut sep_count = 0usize;
    let mut err_sink = CustomPutHook::new(|ctx, raster, rect, src| {
        sep_count += 1;
        if sep_count == 1 {
            return Err(TiffError::Unsupported("injected separate error".into()));
        }
        match src {
            PutHookSource::Contig(cp) => put_contig_default(ctx, raster, rect, cp),
            PutHookSource::Separate(sp) => put_separate_default(ctx, raster, rect, sp),
        }
    });
    let mut sr = vec![0u32; 8];
    assert!(sep_img.get_with_sink(&mut sep_pipe, &mut sr, 4, 2, &mut err_sink).is_err());

    sep_count = 0;
    sep_img.set_stop_on_error(false);
    let mut err_sink2 = CustomPutHook::new(|ctx, raster, rect, src| {
        sep_count += 1;
        if sep_count == 1 {
            return Err(TiffError::Unsupported("injected separate error".into()));
        }
        match src {
            PutHookSource::Contig(cp) => put_contig_default(ctx, raster, rect, cp),
            PutHookSource::Separate(sp) => put_separate_default(ctx, raster, rect, sp),
        }
    });
    assert!(sep_img.get_with_sink(&mut sep_pipe, &mut sr, 4, 2, &mut err_sink2).unwrap());
    assert!(sep_img.had_nonfatal_error());

    // 3. Tiled separate error propagation + read_rgba_strip / read_rgba_tile negative checks
    let tiled_sep = build_doc(|p| {
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
        p.set_field(tags::TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![tags::PHOTOMETRIC_RGB])).unwrap();
        p.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![tags::PLANARCONFIG_SEPARATE])).unwrap();
        p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_NONE])).unwrap();
        for t in 0..3u32 {
            p.write_encoded_tile(t, &[42u8; 256]).unwrap();
        }
    });
    let mut tr = vec![0u32; 256];
    assert!(read_rgba_tile(&mut open_bytes(tiled_sep.clone()), 0, 0, &mut tr).unwrap());
    assert_eq!(tr[0], rgba_pack(42, 42, 42, 255));
    assert!(read_rgba_strip(&mut open_bytes(tiled_sep.clone()), 0, &mut tr).is_err());
    assert!(read_rgba_tile_ext(&mut open_bytes(tiled_sep.clone()), 16, 0, &mut tr, true).is_err());
    assert!(read_rgba_tile_ext(&mut open_bytes(tiled_sep.clone()), 1, 0, &mut tr, true).is_err());
    assert!(read_rgba_tile_ext(&mut open_bytes(tiled_sep.clone()), 0, 0, &mut tr[..10], true).is_err());

    let mut sr2 = vec![0u32; 8];
    assert!(read_rgba_strip(&mut open_bytes(rgb_sep.clone()), 0, &mut sr2[..4]).unwrap());
    assert!(read_rgba_tile(&mut open_bytes(rgb_sep.clone()), 0, 0, &mut sr2).is_err());
    assert!(read_rgba_strip_ext(&mut open_bytes(rgb_sep.clone()), 10, &mut sr2, true).is_err());
    let rgb_rps2 = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 3, tags::PHOTOMETRIC_RGB, 1, 2);
        p.write_encoded_strip(0, &[1u8; 24]).unwrap();
        p.write_encoded_strip(1, &[2u8; 24]).unwrap();
    });
    let mut sr3 = vec![0u32; 8];
    assert!(read_rgba_strip_ext(&mut open_bytes(rgb_rps2), 1, &mut sr3, true).is_err());

    // 4. WindowGeom edge checks: overflow, small buffer, negative offsets, 0x0 / OOB offset
    assert!(img.get(&mut pipe, &mut sub, u32::MAX, 2).is_err());
    assert!(img.get(&mut pipe, &mut sub[..2], 4, 1).is_err());
    img.set_row_offset(-1);
    assert!(img.get(&mut pipe, &mut sub, 2, 1).is_err());
    img.set_row_offset(0);
    img.set_col_offset(0);
    assert!(img.get(&mut pipe, &mut sub, 0, 1).unwrap());
    img.set_col_offset(-1);
    assert!(img.get(&mut pipe, &mut sub, 2, 1).is_err());
    img.set_col_offset(100);
    assert!(img.get(&mut pipe, &mut sub, 2, 1).is_err());
    img.set_col_offset(0);
    img.set_row_offset(100);
    assert!(img.get(&mut pipe, &mut sub, 2, 1).is_err());
    img.set_row_offset(0);

    // 5. AllocTracker memory exhaustion bounds on separate & contig stripped/tiled
    let tiny_single_opts = OpenOptions {
        max_single_mem_alloc: 512,
        max_cumulated_mem_alloc: 16384,
        warn_about_unknown_tags: false,
    };
    let rgb_big = build_doc(|p| {
        set_base_stripped(p, 100, 10, 8, 3, tags::PHOTOMETRIC_RGB, tags::PLANARCONFIG_SEPARATE, 10);
        for s in 0..3u32 {
            p.write_encoded_strip(s, &[0u8; 1000]).unwrap();
        }
    });
    let (mut tp, _) = open_bytes_with_opts(rgb_big.clone(), tiny_single_opts.clone());
    let mut big_r = vec![0u32; 1000];
    assert!(read_rgba_image(&mut tp, 100, 10, &mut big_r, true).is_err());

    let tiled_big_sep = build_doc(|p| {
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![32])).unwrap();
        p.set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![32])).unwrap();
        p.set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![32])).unwrap();
        p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
        p.set_field(tags::TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![tags::PHOTOMETRIC_RGB])).unwrap();
        p.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![tags::PLANARCONFIG_SEPARATE])).unwrap();
        p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_NONE])).unwrap();
        for t in 0..3u32 {
            p.write_encoded_tile(t, &[0u8; 1024]).unwrap();
        }
    });
    let (mut tp_tile, _) = open_bytes_with_opts(tiled_big_sep.clone(), tiny_single_opts);
    let mut tr_big = vec![0u32; 1024];
    assert!(read_rgba_image(&mut tp_tile, 32, 32, &mut tr_big, true).is_err());

    // Multi-plane cumulated tracker exhaustion on plane 1/2 (after plane 0 succeeds)
    let tiny_cum_opts = OpenOptions {
        max_single_mem_alloc: 1500,
        max_cumulated_mem_alloc: 1800,
        warn_about_unknown_tags: false,
    };
    let (mut tp_cum, _) = open_bytes_with_opts(rgb_big, tiny_cum_opts.clone());
    assert!(read_rgba_image(&mut tp_cum, 100, 10, &mut big_r, true).is_err());
    let (mut tp_tile_cum, _) = open_bytes_with_opts(tiled_big_sep, tiny_cum_opts);
    assert!(read_rgba_image(&mut tp_tile_cum, 32, 32, &mut tr_big, true).is_err());

    // 6. Direct put_contig_default / put_separate_default error paths (truncation, unsupported, empty)
    let ctx_luts = RgbaLuts::default();
    let mut meta = *img.meta();
    meta.mode = RgbaDecodeMode::Extended;
    let mut ctx = PutContext {
        meta: &meta,
        luts: &ctx_luts,
        src_offset_bytes: 0,
        src_bit_offset: 0,
        src_mcu_offset: [0, 0],
        source_row: 0,
        raster_row: 0,
        effective_photometric: tags::PHOTOMETRIC_MINISBLACK,
        effective_bps: 8,
        effective_spp: 1,
        flip: orient_flip(Orientation::TopLeft, Orientation::BotLeft),
    };
    let rect_empty = PutRect {
        x: 0,
        y: 0,
        w: 0,
        h: 1,
        fromskew: 0,
        toskew: 0,
        base_index: 0,
    };
    let mut rbuf = [0u32; 16];
    put_contig_default(&ctx, &mut rbuf, rect_empty, &[]).unwrap();
    put_separate_default(
        &ctx,
        &mut rbuf,
        rect_empty,
        SeparatePlanes {
            p0: &[],
            p1: &[],
            p2: &[],
            p3: &[],
        },
    )
    .unwrap();

    let rect = PutRect {
        x: 0,
        y: 0,
        w: 4,
        h: 1,
        fromskew: 0,
        toskew: 0,
        base_index: 0,
    };
    // Truncated / missing LUT / unsupported bps & photometric in put_contig_default & put_separate_default
    assert!(put_contig_default(&ctx, &mut rbuf, rect, &[]).is_err());
    let mut ctx_luts2 = RgbaLuts {
        bw_map: Some(vec![0u32; 256]),
        ..Default::default()
    };
    ctx.luts = &ctx_luts2;
    assert!(put_contig_default(&ctx, &mut rbuf, rect, &[0u8; 2]).is_err());
    ctx.effective_bps = 24;
    ctx.effective_spp = 2;
    assert!(put_contig_default(&ctx, &mut rbuf, rect, &[0u8; 40]).is_err());
    assert!(put_separate_default(
        &ctx,
        &mut rbuf,
        rect,
        SeparatePlanes {
            p0: &[0; 40],
            p1: &[0; 40],
            p2: &[],
            p3: &[]
        }
    )
    .is_err());
    ctx.effective_photometric = 42;
    assert!(put_contig_default(&ctx, &mut rbuf, rect, &[0u8; 40]).is_err());
    assert!(put_separate_default(
        &ctx,
        &mut rbuf,
        rect,
        SeparatePlanes {
            p0: &[0; 40],
            p1: &[],
            p2: &[],
            p3: &[]
        }
    )
    .is_err());
    let _ = &mut ctx_luts2;

    // Palette / RGB / CMYK / YCbCr / CIELab truncated & unsupported paths
    for photo in [
        tags::PHOTOMETRIC_PALETTE,
        tags::PHOTOMETRIC_RGB,
        tags::PHOTOMETRIC_SEPARATED,
        tags::PHOTOMETRIC_YCBCR,
        tags::PHOTOMETRIC_CIELAB,
    ] {
        let l_empty = RgbaLuts::default();
        let m2 = RgbaImageMeta {
            ycbcr_subsampling: [2, 2],
            ..meta
        };
        let c_empty = PutContext {
            meta: &m2,
            luts: &l_empty,
            src_offset_bytes: 0,
            src_bit_offset: 0,
            src_mcu_offset: [0, 0],
            source_row: 0,
            raster_row: 0,
            effective_photometric: photo,
            effective_bps: 8,
            effective_spp: if photo == tags::PHOTOMETRIC_SEPARATED { 4 } else { 3 },
            flip: orient_flip(Orientation::TopLeft, Orientation::BotLeft),
        };
        assert!(put_contig_default(&c_empty, &mut rbuf, rect, &[]).is_err());
        if photo != tags::PHOTOMETRIC_PALETTE {
            assert!(put_separate_default(
                &c_empty,
                &mut rbuf,
                rect,
                SeparatePlanes {
                    p0: &[],
                    p1: &[],
                    p2: &[],
                    p3: &[]
                }
            )
            .is_err());
        }
        let l_with_cmap = RgbaLuts {
            red_cmap: Some(vec![0; 256]),
            green_cmap: Some(vec![0; 256]),
            blue_cmap: Some(vec![0; 256]),
            ..Default::default()
        };
        let c2 = PutContext {
            luts: &l_with_cmap,
            effective_bps: 24,
            ..c_empty
        };
        assert!(put_contig_default(&c2, &mut rbuf, rect, &[0u8; 100]).is_err());
        if matches!(
            photo,
            tags::PHOTOMETRIC_RGB | tags::PHOTOMETRIC_SEPARATED
        ) {
            assert!(put_separate_default(
                &c2,
                &mut rbuf,
                rect,
                SeparatePlanes {
                    p0: &[0; 100],
                    p1: &[0; 100],
                    p2: &[0; 100],
                    p3: &[0; 100],
                }
            )
            .is_err());
        }
    }

    // 7. Coverage for orientation_flip, WhitePoint numeric tag types, short ColorMap/YCbCr, SGILOG+RGB,
    // sub-byte RGB spp=3, MINISWHITE separate 16-bit, 8-bit separate gray UNSPECIFIED, RGB alpha=None,
    // and corrupt separate strip/tile error paths.
    assert_eq!(img.orientation_flip().bits(), 0);

    for wp_val in [
        TagValue::Float(vec![0.3127, 0.3290]),
        TagValue::Double(vec![0.3127, 0.3290]),
        TagValue::Short(vec![1, 2]),
        TagValue::Long(vec![1, 2]),
        TagValue::SLong(vec![1, 2]),
    ] {
        let wp_doc = build_doc(|p| {
            set_base_stripped(p, 2, 1, 8, 3, tags::PHOTOMETRIC_CIELAB, 1, 1);
            p.set_field(tags::TIFFTAG_WHITEPOINT, wp_val).unwrap();
            p.write_encoded_strip(0, &[128u8; 6]).unwrap();
        });
        assert!(RgbaImage::begin(&mut open_bytes(wp_doc), false).is_ok());
    }
    assert!(crate::validate::tag_value_to_f32_array::<2>(&TagValue::Ascii(b"bad".to_vec())).is_none());

    // Short ColorMap fails Begin cleanly
    let short_cmap = build_doc(|p| {
        set_base_stripped(p, 2, 1, 8, 1, tags::PHOTOMETRIC_PALETTE, 1, 1);
        p.set_field(tags::TIFFTAG_COLORMAP, TagValue::Short(vec![0; 10])).unwrap();
        p.write_encoded_strip(0, &[1u8, 2]).unwrap();
    });
    assert!(RgbaImage::begin(&mut open_bytes(short_cmap), false).is_err());

    {
        let mut p = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
        set_base_stripped(&mut p, 4, 4, 8, 3, tags::PHOTOMETRIC_YCBCR, 1, 4);
        assert!(rgba_image_ok(&p).is_ok());
    }
    {
        let mut p = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
        set_base_stripped(&mut p, 4, 4, 8, 3, tags::PHOTOMETRIC_RGB, 1, 4);
        p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_SGILOG])).unwrap();
        assert!(rgba_image_ok(&p).is_ok());
    }

    // Sub-byte 4-bit RGB spp=3 (no alpha) + Extended 8-bit CMYK DotRange=[0, 255] + 16-bit MINISWHITE separate
    let rgb4_spp3 = build_doc(|p| {
        set_base_stripped(p, 2, 1, 4, 3, tags::PHOTOMETRIC_RGB, 1, 1);
        p.write_encoded_strip(0, &[0xF0, 0xAF, 0x55]).unwrap();
    });
    let mut r4 = vec![0u32; 2];
    assert!(
        RgbaImage::begin_with_mode(&mut open_bytes(rgb4_spp3.clone()), true, RgbaDecodeMode::Extended)
            .unwrap()
            .get(&mut open_bytes(rgb4_spp3), &mut r4, 2, 1)
            .unwrap()
    );

    let cmyk8_full = build_doc(|p| {
        set_base_stripped(p, 2, 1, 8, 4, tags::PHOTOMETRIC_SEPARATED, 1, 1);
        p.set_field(tags::TIFFTAG_DOTRANGE, TagValue::Short(vec![0, 255])).unwrap();
        p.write_encoded_strip(0, &[0, 0, 0, 0, 255, 255, 255, 0]).unwrap();
    });
    let mut r_cmyk = vec![0u32; 2];
    assert!(
        RgbaImage::begin_with_mode(&mut open_bytes(cmyk8_full.clone()), true, RgbaDecodeMode::Extended)
            .unwrap()
            .get(&mut open_bytes(cmyk8_full), &mut r_cmyk, 2, 1)
            .unwrap()
    );

    let gray16_white_sep = build_doc(|p| {
        set_base_stripped(p, 2, 1, 16, 2, tags::PHOTOMETRIC_MINISWHITE, 2, 1);
        p.set_field(tags::TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![tags::EXTRASAMPLE_UNSPECIFIED]))
            .unwrap();
        p.write_encoded_strip(0, &[0u8, 0, 255, 255]).unwrap();
        p.write_encoded_strip(1, &[255u8, 255, 255, 255]).unwrap();
    });
    let mut r_gw = vec![0u32; 2];
    assert!(read_rgba_image(&mut open_bytes(gray16_white_sep), 2, 1, &mut r_gw, true).unwrap());

    // Direct RGB 16/32-bit alpha=None + truncated 4-bit RGB / 16-bit palette / 8-bit CMYK contig
    let b16_lut = build_bitdepth_16_to_8_lut();
    let luts_16 = RgbaLuts {
        bitdepth_16_to_8: Some(Cow::Owned(b16_lut)),
        cmap16: Some([vec![0; 65536], vec![0; 65536], vec![0; 65536]]),
        red_cmap: Some(vec![0; 256]),
        green_cmap: Some(vec![0; 256]),
        blue_cmap: Some(vec![0; 256]),
        ..Default::default()
    };
    let meta_noalpha = RgbaImageMeta {
        alpha: AlphaKind::None,
        mode: RgbaDecodeMode::Extended,
        ..meta
    };
    for (photo, bps, spp) in [
        (tags::PHOTOMETRIC_RGB, 16u16, 4u16),
        (tags::PHOTOMETRIC_RGB, 32, 4),
    ] {
        let c_na = PutContext {
            meta: &meta_noalpha,
            luts: &luts_16,
            src_offset_bytes: 0,
            src_bit_offset: 0,
            src_mcu_offset: [0, 0],
            source_row: 0,
            raster_row: 0,
            effective_photometric: photo,
            effective_bps: bps,
            effective_spp: spp,
            flip: orient_flip(Orientation::TopLeft, Orientation::BotLeft),
        };
        let buf = vec![0u8; 4 * (spp as usize) * (bps as usize / 8)];
        put_contig_default(&c_na, &mut rbuf, rect, &buf).unwrap();
        put_separate_default(
            &c_na,
            &mut rbuf,
            rect,
            SeparatePlanes {
                p0: &buf,
                p1: &buf,
                p2: &buf,
                p3: &buf,
            },
        )
        .unwrap();
    }

    for (photo, bps, spp, slice) in [
        (tags::PHOTOMETRIC_MINISBLACK, 8u16, 2u16, &[0u8; 2][..]),
        (tags::PHOTOMETRIC_PALETTE, 8, 2, &[0u8; 2]),
        (tags::PHOTOMETRIC_PALETTE, 16, 1, &[0u8; 2]),
        (tags::PHOTOMETRIC_RGB, 4, 3, &[0u8; 2]),
    ] {
        let c_tr = PutContext {
            meta: &meta_noalpha,
            luts: &luts_16,
            src_offset_bytes: 0,
            src_bit_offset: 0,
            src_mcu_offset: [0, 0],
            source_row: 0,
            raster_row: 0,
            effective_photometric: photo,
            effective_bps: bps,
            effective_spp: spp,
            flip: orient_flip(Orientation::TopLeft, Orientation::BotLeft),
        };
        assert!(put_contig_default(&c_tr, &mut rbuf, rect, slice).is_err());
    }

    // Corrupt separate strip & corrupt separate tile LZW payload -> read_separate_chunk failure
    for tiled in [false, true] {
        let mut doc = build_doc(|p| {
            if tiled {
                p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
                p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
                p.set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
                p.set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
                p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
                p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
                p.set_field(tags::TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![tags::PHOTOMETRIC_RGB])).unwrap();
                p.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![tags::PLANARCONFIG_SEPARATE])).unwrap();
                p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_LZW])).unwrap();
                for t in 0..3u32 {
                    p.write_encoded_tile(t, &[11u8; 256]).unwrap();
                }
            } else {
                set_base_stripped(p, 8, 2, 8, 3, tags::PHOTOMETRIC_RGB, tags::PLANARCONFIG_SEPARATE, 1);
                p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_LZW])).unwrap();
                for s in 0..6u32 {
                    p.write_encoded_strip(s, &[22u8; 8]).unwrap();
                }
            }
        });
        let (off, cnt) = {
            let p = open_bytes(doc.clone());
            let tag_o = if tiled { tags::TIFFTAG_TILEOFFSETS } else { tags::TIFFTAG_STRIPOFFSETS };
            let tag_c = if tiled { tags::TIFFTAG_TILEBYTECOUNTS } else { tags::TIFFTAG_STRIPBYTECOUNTS };
            let o = match p.get_field(tag_o).unwrap().as_ref() {
                TagValue::Long(v) => v[0] as usize,
                _ => panic!(),
            };
            let c = match p.get_field(tag_c).unwrap().as_ref() {
                TagValue::Long(v) => v[0] as usize,
                _ => panic!(),
            };
            (o, c)
        };
        for b in &mut doc[off..off + cnt] {
            *b = 0xff;
        }
        let mut out = vec![0u32; 256];
        let (w, h) = if tiled { (16, 16) } else { (8, 2) };
        assert!(read_rgba_image(&mut open_bytes(doc.clone()), w, h, &mut out, true).is_err());
        assert!(read_rgba_image(&mut open_bytes(doc), w, h, &mut out, false).unwrap());
    }

    // 8. Final region-coverage sweep: contig OOM (strip & tile), CustomPutHook sink Err (contig strip/tile, sep tile),
    // tiled separate YCbCr raw chroma tiles, read_rgba_* wrappers error paths, and subbyte/32-bit separate gray/RGB spp=3.
    let tiny_contig_opts = OpenOptions {
        max_single_mem_alloc: 512,
        max_cumulated_mem_alloc: 16384,
        warn_about_unknown_tags: false,
    };
    let strip_contig_big = build_doc(|p| {
        set_base_stripped(p, 100, 10, 8, 3, tags::PHOTOMETRIC_RGB, 1, 10);
        p.write_encoded_strip(0, &[0u8; 3000]).unwrap();
    });
    let (mut p_sc, _) = open_bytes_with_opts(strip_contig_big.clone(), tiny_contig_opts.clone());
    let mut big_r2 = vec![0u32; 1000];
    assert!(read_rgba_image(&mut p_sc, 100, 10, &mut big_r2, true).is_err());

    let tile_contig_big = build_doc(|p| {
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
        p.set_field(tags::TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![tags::PHOTOMETRIC_RGB])).unwrap();
        p.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![1])).unwrap();
        p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_NONE])).unwrap();
        p.write_encoded_tile(0, &[0u8; 16 * 16 * 3]).unwrap();
    });
    let (mut p_tc, _) = open_bytes_with_opts(tile_contig_big.clone(), tiny_contig_opts);
    let mut tr_tc = vec![0u32; 256];
    assert!(read_rgba_image(&mut p_tc, 16, 16, &mut tr_tc, true).is_err());

    // CustomPutHook failing on contig stripped, contig tiled, and separate tiled (stop=true and stop=false)
    for (doc_bytes, w, h) in [
        (strip_contig_big, 100u32, 10u32),
        (tile_contig_big, 16, 16),
        (tiled_sep.clone(), 16, 16),
    ] {
        for stop in [true, false] {
            let mut p = open_bytes(doc_bytes.clone());
            let mut i = RgbaImage::begin(&mut p, stop).unwrap();
            let mut fail_sink = CustomPutHook::new(|_, _, _, _| {
                Err(TiffError::Unsupported("sink fail".into()))
            });
            let mut out = vec![0u32; (w * h) as usize];
            let res = i.get_with_sink(&mut p, &mut out, w, h, &mut fail_sink);
            if stop {
                assert!(res.is_err());
            } else {
                assert!(res.unwrap());
                assert!(i.had_nonfatal_error());
            }
            i.end(&mut p);
        }
    }

    // Tiled separate YCbCr [2, 2] -> hits read_raw_tile for chroma planes in Extended mode
    let ycbcr_tiled_sep = build_doc(|p| {
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
        p.set_field(tags::TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![tags::PHOTOMETRIC_YCBCR])).unwrap();
        p.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![tags::PLANARCONFIG_SEPARATE])).unwrap();
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2])).unwrap();
        p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_NONE])).unwrap();
        p.write_raw_tile(0, &[180u8; 256]).unwrap();
        p.write_raw_tile(1, &[128u8; 64]).unwrap();
        p.write_raw_tile(2, &[128u8; 64]).unwrap();
    });
    let mut pyts = open_bytes(ycbcr_tiled_sep);
    let mut iyts = RgbaImage::begin_with_mode(&mut pyts, true, RgbaDecodeMode::Extended).unwrap();
    let mut ryts = vec![0u32; 256];
    assert!(iyts.get(&mut pyts, &mut ryts, 16, 16).unwrap());

    // Unsupported begin + short raster inside read_rgba_image_oriented, read_rgba_strip_ext, read_rgba_tile_ext
    let u32_strip = build_doc(|p| {
        set_base_stripped(p, 4, 4, 32, 1, tags::PHOTOMETRIC_MINISBLACK, 1, 4);
        p.write_encoded_strip(0, &[0u8; 64]).unwrap();
    });
    let u32_tile = build_doc(|p| {
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![32])).unwrap();
        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
        p.set_field(tags::TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![tags::PHOTOMETRIC_MINISBLACK])).unwrap();
        p.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![1])).unwrap();
        p.write_encoded_tile(0, &[0u8; 1024]).unwrap();
    });
    assert!(read_rgba_image_oriented(&mut open_bytes(u32_strip.clone()), 4, 4, &mut [0; 16], Orientation::BotLeft, true).is_err());
    assert!(read_rgba_strip_ext(&mut open_bytes(u32_strip), 0, &mut [0; 16], true).is_err());
    assert!(read_rgba_tile_ext(&mut open_bytes(u32_tile), 0, 0, &mut [0; 256], true).is_err());
    assert!(read_rgba_strip_ext(&mut open_bytes(rgb_sep.clone()), 0, &mut [0; 1], true).is_err());

    // Corrupt tile with read_rgba_tile_ext returning Err on tile read
    let mut corrupt_tile_doc = build_doc(|p| {
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
        p.set_field(tags::TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![tags::PHOTOMETRIC_RGB])).unwrap();
        p.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![1])).unwrap();
        p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_LZW])).unwrap();
        p.write_encoded_tile(0, &[9u8; 768]).unwrap();
    });
    let (toff, tcnt) = {
        let p = open_bytes(corrupt_tile_doc.clone());
        let o = match p.get_field(tags::TIFFTAG_TILEOFFSETS).unwrap().as_ref() {
            TagValue::Long(v) => v[0] as usize,
            _ => panic!(),
        };
        let c = match p.get_field(tags::TIFFTAG_TILEBYTECOUNTS).unwrap().as_ref() {
            TagValue::Long(v) => v[0] as usize,
            _ => panic!(),
        };
        (o, c)
    };
    for b in &mut corrupt_tile_doc[toff..toff + tcnt] {
        *b = 0xff;
    }
    assert!(read_rgba_tile_ext(&mut open_bytes(corrupt_tile_doc), 0, 0, &mut [0u32; 256], true).is_err());

    // Direct put_separate_default variants: 4-bit gray spp=1, 32-bit MINISBLACK gray spp=1, 4-bit RGB spp=3
    let luts_sep = RgbaLuts::default();
    let meta_sep = RgbaImageMeta {
        alpha: AlphaKind::None,
        mode: RgbaDecodeMode::Extended,
        sampleformat: tags::SAMPLEFORMAT_UINT,
        ..meta
    };
    let planes_sep = SeparatePlanes {
        p0: &[0x12, 0x34, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        p1: &[0x56, 0x78, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        p2: &[0x9A, 0xBC, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        p3: &[],
    };
    for (photo, bps, spp) in [
        (tags::PHOTOMETRIC_MINISBLACK, 4u16, 1u16),
        (tags::PHOTOMETRIC_MINISBLACK, 32, 1),
        (tags::PHOTOMETRIC_RGB, 4, 3),
    ] {
        let cs = PutContext {
            meta: &meta_sep,
            luts: &luts_sep,
            src_offset_bytes: 0,
            src_bit_offset: 0,
            src_mcu_offset: [0, 0],
            source_row: 0,
            raster_row: 0,
            effective_photometric: photo,
            effective_bps: bps,
            effective_spp: spp,
            flip: orient_flip(Orientation::TopLeft, Orientation::BotLeft),
        };
        put_separate_default(&cs, &mut rbuf, rect, planes_sep).unwrap();
    }

    let _ = DiagArg::Str(String::new());
}

#[test]
fn test_stage5_p0_guards_and_lut_preconditions() {
    // 1. ExtraSamples count >= SamplesPerPixel rejected; Lab 1/2/4/32 rejected; Extended constraints
    let bad_extra = build_doc(|p| {
        set_base_stripped(p, 2, 2, 8, 2, tags::PHOTOMETRIC_MINISBLACK, 1, 2);
        p.set_field(
            tags::TIFFTAG_EXTRASAMPLES,
            TagValue::Short(vec![
                tags::EXTRASAMPLE_ASSOCALPHA,
                tags::EXTRASAMPLE_UNASSALPHA,
            ]),
        )
        .unwrap();
        p.write_encoded_strip(0, &[0u8; 8]).unwrap();
    });
    assert!(rgba_image_ok(&open_bytes(bad_extra)).is_err());

    for lab_bps in [1u16, 2, 4, 32] {
        for photo in [
            tags::PHOTOMETRIC_CIELAB,
            tags::PHOTOMETRIC_ICCLAB,
            tags::PHOTOMETRIC_ITULAB,
        ] {
            let mut p = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
            set_base_stripped(&mut p, 4, 4, lab_bps, 3, photo, 1, 4);
            assert!(rgba_image_ok_with_mode(&p, RgbaDecodeMode::Extended).is_err());
        }
    }

    // Extended YCbCr requires bps=8; Extended CMYK requires bps in {8, 16}; Extended Palette/LogL contig
    for (bps, spp, photo, planar) in [
        (16u16, 3u16, tags::PHOTOMETRIC_YCBCR, tags::PLANARCONFIG_CONTIG),
        (32, 4, tags::PHOTOMETRIC_SEPARATED, tags::PLANARCONFIG_CONTIG),
        (8, 2, tags::PHOTOMETRIC_PALETTE, tags::PLANARCONFIG_SEPARATE),
        (8, 1, tags::PHOTOMETRIC_LOGL, tags::PLANARCONFIG_SEPARATE),
    ] {
        let mut p = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
        set_base_stripped(&mut p, 4, 4, bps, spp, photo, planar, 4);
        if photo == tags::PHOTOMETRIC_LOGL {
            p.set_field(
                tags::TIFFTAG_COMPRESSION,
                TagValue::Short(vec![tags::COMPRESSION_SGILOG]),
            )
            .unwrap();
        }
        assert!(rgba_image_ok_with_mode(&p, RgbaDecodeMode::Extended).is_err());
    }

    // 2. LogLuv 32-bit float in OK + bad spp/extra rejected; CCITT missing photometric fallback
    let mut p_lluv = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
    set_base_stripped(&mut p_lluv, 4, 4, 32, 3, tags::PHOTOMETRIC_LOGLUV, 1, 4);
    p_lluv
        .set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_SGILOG]))
        .unwrap();
    p_lluv
        .set_field(tags::TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![tags::SAMPLEFORMAT_IEEEFP]))
        .unwrap();
    assert!(rgba_image_ok(&p_lluv).is_err());

    let mut p_lluv_extra = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
    set_base_stripped(&mut p_lluv_extra, 4, 4, 16, 4, tags::PHOTOMETRIC_LOGLUV, 1, 4);
    p_lluv_extra
        .set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_SGILOG]))
        .unwrap();
    p_lluv_extra
        .set_field(
            tags::TIFFTAG_EXTRASAMPLES,
            TagValue::Short(vec![tags::EXTRASAMPLE_ASSOCALPHA]),
        )
        .unwrap();
    assert!(rgba_image_ok(&p_lluv_extra).is_err());

    // 3. YCbCr invalid coefficients / RefBlackWhite rejected in Begin
    for bad_tag in [
        (tags::TIFFTAG_YCBCRCOEFFICIENTS, TagValue::Float(vec![0.299, 0.0, 0.114])),
        (tags::TIFFTAG_YCBCRCOEFFICIENTS, TagValue::Float(vec![f32::NAN, 0.587, 0.114])),
        (tags::TIFFTAG_REFERENCEBLACKWHITE, TagValue::Float(vec![f32::INFINITY, 255.0, 128.0, 255.0, 128.0, 255.0])),
    ] {
        let bad_y = build_doc(|p| {
            set_base_stripped(p, 4, 4, 8, 3, tags::PHOTOMETRIC_YCBCR, 1, 4);
            p.set_field(bad_tag.0, bad_tag.1).unwrap();
            p.write_raw_strip(0, &[128u8; 24]).unwrap();
        });
        assert!(RgbaImage::begin(&mut open_bytes(bad_y), false).is_err());
    }

    // 4. PutRect::try_dst_row_mut, kernel fromskew/bit_off/mcu_off/LUT length & Lab bps=4 guards
    let mut rbuf = [0u32; 8];
    let bad_rect_neg = PutRect {
        x: 0,
        y: 0,
        w: 2,
        h: 1,
        fromskew: -5,
        toskew: 0,
        base_index: 0,
    };
    let bad_rect_toskew = PutRect {
        x: 0,
        y: 0,
        w: 2,
        h: 2,
        fromskew: 0,
        toskew: -10,
        base_index: 0,
    };
    assert!(bad_rect_toskew.try_dst_row_mut(&mut rbuf, 1).is_err());
    let overflow_rect = PutRect {
        x: 0,
        y: 0,
        w: 2,
        h: 2,
        fromskew: 0,
        toskew: i64::MAX,
        base_index: 0,
    };
    assert!(overflow_rect.try_dst_row_mut(&mut rbuf, 1).is_err());

    let meta_base = RgbaImageMeta {
        width: 4,
        height: 4,
        bitspersample: 8,
        samplesperpixel: 4,
        sampleformat: tags::SAMPLEFORMAT_UINT,
        photometric: tags::PHOTOMETRIC_RGB,
        effective_photometric: tags::PHOTOMETRIC_RGB,
        source_photometric: tags::PHOTOMETRIC_RGB,
        compression: tags::COMPRESSION_NONE,
        planarconfig: tags::PLANARCONFIG_CONTIG,
        orientation: Orientation::TopLeft,
        req_orientation: Orientation::BotLeft,
        alpha: AlphaKind::Unassociated,
        is_contig: true,
        stop_on_error: true,
        mode: RgbaDecodeMode::Extended,
        row_offset: 0,
        col_offset: 0,
        ycbcr_subsampling: [2, 2],
        dot_range: [0, 255],
    };
    let short_luts = RgbaLuts {
        ua_to_aa: Some(Cow::Owned(vec![0u8; 10])),
        bitdepth_16_to_8: Some(Cow::Owned(vec![0u8; 10])),
        map: Some(vec![0u8; 10]),
        bw_map: Some(vec![0u32; 10]),
        pal_map: Some(vec![0u32; 10]),
        red_cmap: Some(vec![0u8; 10]),
        green_cmap: Some(vec![0u8; 10]),
        blue_cmap: Some(vec![0u8; 10]),
        cmap16: Some([vec![0u16; 10], vec![0u16; 10], vec![0u16; 10]]),
        ..Default::default()
    };
    let rect_ok = PutRect {
        x: 0,
        y: 0,
        w: 2,
        h: 1,
        fromskew: 0,
        toskew: 0,
        base_index: 0,
    };
    let ctx_short_ua = PutContext {
        meta: &meta_base,
        luts: &short_luts,
        src_offset_bytes: 0,
        src_bit_offset: 0,
        src_mcu_offset: [0, 0],
        source_row: 0,
        raster_row: 0,
        effective_photometric: tags::PHOTOMETRIC_RGB,
        effective_bps: 8,
        effective_spp: 4,
        flip: OrientFlip::default(),
    };
    // Short UaToAa / Bitdepth16To8 / BWmap / PALmap / Map / CMap16 must Err instead of panic
    assert!(put_contig_default(&ctx_short_ua, &mut rbuf, rect_ok, &[0u8; 32]).is_err());
    assert!(put_contig_default(&ctx_short_ua, &mut rbuf, bad_rect_neg, &[0u8; 32]).is_err());
    assert!(
        put_contig_default(
            &PutContext {
                effective_bps: 4,
                effective_spp: 3,
                src_bit_offset: 7,
                ..ctx_short_ua
            },
            &mut rbuf,
            rect_ok,
            &[0u8; 32],
        )
        .is_err()
    );
    assert!(
        put_contig_default(
            &PutContext {
                effective_photometric: tags::PHOTOMETRIC_CIELAB,
                effective_bps: 4,
                effective_spp: 3,
                ..ctx_short_ua
            },
            &mut rbuf,
            rect_ok,
            &[0u8; 32],
        )
        .is_err()
    );
    assert!(
        put_separate_default(
            &PutContext {
                effective_photometric: tags::PHOTOMETRIC_CIELAB,
                effective_bps: 4,
                effective_spp: 3,
                ..ctx_short_ua
            },
            &mut rbuf,
            rect_ok,
            SeparatePlanes {
                p0: &[0u8; 32],
                p1: &[0u8; 32],
                p2: &[0u8; 32],
                p3: &[],
            },
        )
        .is_err()
    );
    let m_y0 = RgbaImageMeta {
        ycbcr_subsampling: [0, 2],
        ..meta_base
    };
    assert!(
        put_contig_default(
            &PutContext {
                meta: &m_y0,
                effective_photometric: tags::PHOTOMETRIC_YCBCR,
                effective_bps: 8,
                effective_spp: 3,
                ..ctx_short_ua
            },
            &mut rbuf,
            rect_ok,
            &[0u8; 32],
        )
        .is_err()
    );
    assert!(
        put_contig_default(
            &PutContext {
                effective_photometric: tags::PHOTOMETRIC_YCBCR,
                effective_bps: 8,
                effective_spp: 3,
                src_mcu_offset: [3, 0],
                ..ctx_short_ua
            },
            &mut rbuf,
            rect_ok,
            &[0u8; 32],
        )
        .is_err()
    );
}

#[test]
fn test_stage5_r_plus_restore_cumulative_tracker_fill_order_and_ext_helpers() {
    // 1. In "r+" mode, SGILOGDATAFMT/JPEGCOLORMODE pseudo-tag writes restore cleanly on end() and read_rgba_*
    let sgilog_doc = build_doc(|p| {
        set_base_stripped(p, 2, 2, 16, 3, tags::PHOTOMETRIC_LOGLUV, 1, 2);
        p.set_field(
            tags::TIFFTAG_COMPRESSION,
            TagValue::Short(vec![tags::COMPRESSION_SGILOG]),
        )
        .unwrap();
        p.set_field(tags::TIFFTAG_SGILOGDATAFMT, TagValue::SLong(vec![tags::SGILOGDATAFMT_16BIT]))
            .unwrap();
        p.write_encoded_strip(0, &[100u8; 2 * 2 * 6]).unwrap();
    });
    let rplus_io = Arc::new(Mutex::new(MemoryIo::from_vec(sgilog_doc, "rplus.tif")));
    #[derive(Clone)]
    struct ArcMemIo(Arc<Mutex<MemoryIo>>);
    impl TiffIo for ArcMemIo {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
            self.0.lock().unwrap().read_at(offset, buf)
        }
        fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
            self.0.lock().unwrap().write_at(offset, buf)
        }
        fn size(&mut self) -> TiffResult<u64> {
            self.0.lock().unwrap().size()
        }
        fn flush(&mut self) -> TiffResult<()> {
            self.0.lock().unwrap().flush()
        }
        fn seek_end(&mut self) -> TiffResult<u64> {
            self.0.lock().unwrap().seek_end()
        }
    }
    let mut rplus_pipe = TiffPipeline::open(Box::new(ArcMemIo(rplus_io)), "r+").unwrap();
    assert!(!rplus_pipe.doc().current_dir().is_dirty());
    let img = RgbaImage::begin(&mut rplus_pipe, true).unwrap();
    assert_eq!(img.meta().bitspersample, 8);
    assert_eq!(img.meta().photometric, tags::PHOTOMETRIC_RGB);
    assert_eq!(img.meta().effective_photometric, tags::PHOTOMETRIC_LOGLUV);
    assert_eq!(img.meta().source_photometric, tags::PHOTOMETRIC_LOGLUV);
    img.end(&mut rplus_pipe);
    assert!(
        !rplus_pipe.doc().current_dir().is_dirty(),
        "r+ directory must remain clean after RgbaImage::end"
    );
    assert_eq!(
        rplus_pipe
            .get_field(tags::TIFFTAG_BITSPERSAMPLE)
            .unwrap()
            .as_u16(),
        Some(16)
    );

    // 2. Cumulative AllocTracker enforcement across LUTs + chunk buffers and clean release on end()
    let rgb_small = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 1, tags::PHOTOMETRIC_MINISBLACK, 1, 4);
        p.write_encoded_strip(0, &[128u8; 16]).unwrap();
    });
    let opts_tight = OpenOptions {
        max_single_mem_alloc: 65536,
        max_cumulated_mem_alloc: 1600,
        warn_about_unknown_tags: false,
    };
    let (mut p_tight, _) = open_bytes_with_opts(rgb_small.clone(), opts_tight);
    let tracker_before = p_tight.tracker().current_cumulated();
    let img_tight = RgbaImage::begin(&mut p_tight, true).unwrap();
    let during_lut = p_tight.tracker().current_cumulated();
    assert!(during_lut > tracker_before);
    img_tight.end(&mut p_tight);
    assert_eq!(p_tight.tracker().current_cumulated(), tracker_before);

    let opts_too_small_lut = OpenOptions {
        max_single_mem_alloc: 2048,
        max_cumulated_mem_alloc: 700,
        warn_about_unknown_tags: false,
    };
    let (mut p_fail_lut, _) = open_bytes_with_opts(rgb_small, opts_too_small_lut);
    let after_open = p_fail_lut.tracker().current_cumulated();
    assert!(RgbaImage::begin(&mut p_fail_lut, true).is_err());
    assert_eq!(p_fail_lut.tracker().current_cumulated(), after_open);

    // 3. FillOrder = LSB2MSB reversal on raw uncompressed YCbCr [2, 2]
    let lsb_ycbcr = build_doc(|p| {
        set_base_stripped(p, 2, 2, 8, 3, tags::PHOTOMETRIC_YCBCR, 1, 2);
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2])).unwrap();
        p.set_field(
            tags::TIFFTAG_FILLORDER,
            TagValue::Short(vec![tags::FILLORDER_LSB2MSB]),
        )
        .unwrap();
        let mut raw = [180u8, 180, 180, 180, 128, 128];
        tiff_core::swab::reverse_bits(&mut raw);
        p.write_raw_strip(0, &raw).unwrap();
    });
    let mut p_lsb = open_bytes(lsb_ycbcr);
    let mut r_lsb = vec![0u32; 4];
    assert!(read_rgba_image(&mut p_lsb, 2, 2, &mut r_lsb, true).unwrap());
    assert_eq!(r_lsb[0], rgba_pack(180, 180, 180, 255));

    // 4. strip_rows / tile_extent / read_rgba_strip_oriented / read_rgba_tile_oriented + UNSPECIFIED spp>3
    let multi_strip = build_doc(|p| {
        set_base_stripped(p, 2, 3, 8, 4, tags::PHOTOMETRIC_RGB, 1, 2);
        p.set_field(
            tags::TIFFTAG_EXTRASAMPLES,
            TagValue::Short(vec![tags::EXTRASAMPLE_UNSPECIFIED]),
        )
        .unwrap();
        p.write_encoded_strip(0, &[100, 100, 100, 128, 100, 100, 100, 128, 50, 50, 50, 255, 50, 50, 50, 255]).unwrap();
        p.write_encoded_strip(1, &[200, 200, 200, 255, 200, 200, 200, 255]).unwrap();
    });
    let mut ps = open_bytes(multi_strip.clone());
    let is_strip = RgbaImage::begin(&mut ps, true).unwrap();
    assert_eq!(is_strip.meta().alpha, AlphaKind::Associated);
    assert_eq!(is_strip.rows_per_strip(), 2);
    assert_eq!(is_strip.strip_rows(&ps, 0).unwrap(), 2);
    assert_eq!(is_strip.strip_rows(&ps, 2).unwrap(), 1);
    assert!(is_strip.tile_extent(&ps, 0, 0).is_err());
    is_strip.end(&mut ps);
    let mut s_out = vec![0u32; 4];
    assert!(read_rgba_strip_oriented(
        &mut open_bytes(multi_strip),
        0,
        &mut s_out,
        Orientation::TopLeft,
        true
    )
    .unwrap());
    assert_eq!(s_out[0], rgba_pack(100, 100, 100, 128));
    assert_eq!(s_out[2], rgba_pack(50, 50, 50, 255));

    let edge_tile = build_doc(|p| {
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![20])).unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![18])).unwrap();
        p.set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
        p.set_field(tags::TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![tags::PHOTOMETRIC_RGB])).unwrap();
        p.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![1])).unwrap();
        for t in 0..4u32 {
            p.write_encoded_tile(t, &vec![(t as u8 + 1) * 40; 16 * 16 * 3]).unwrap();
        }
    });
    let mut pt = open_bytes(edge_tile.clone());
    let it = RgbaImage::begin(&mut pt, true).unwrap();
    assert_eq!(it.tile_size(), (16, 16));
    assert_eq!(it.tile_extent(&pt, 16, 16).unwrap(), (4, 2));
    assert!(it.strip_rows(&pt, 0).is_err());
    it.end(&mut pt);
    let mut t_out = vec![0u32; 256];
    assert!(read_rgba_tile_oriented(
        &mut open_bytes(edge_tile),
        16,
        0,
        &mut t_out,
        Orientation::TopLeft,
        true
    )
    .unwrap());
    assert_eq!(t_out[0], rgba_pack(80, 80, 80, 255));
}

#[test]
fn test_wave5c_coverage_completion() {
    use tiff_codecs::codec::{ChunkInfo, CompressionCodec};
    use tiff_core::alloc::AllocTracker;
    use tiff_io::codec_hooks::CodecFieldVal;

    // 1. Contig & Extended separate YCbCr [2, 2] odd subwindow (x_off > 0, y_off > 0) vs full decode
    let ycbcr_contig = build_doc(|p| {
        set_base_stripped(p, 6, 4, 8, 3, tags::PHOTOMETRIC_YCBCR, tags::PLANARCONFIG_CONTIG, 4);
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2])).unwrap();
        let raw: Vec<u8> = (0..(3 * 2 * 6)).map(|i| 80 + ((i * 11) & 127) as u8).collect();
        p.write_raw_strip(0, &raw).unwrap();
    });
    let mut full_c = vec![0u32; 6 * 4];
    read_rgba_image_oriented(&mut open_bytes(ycbcr_contig.clone()), 6, 4, &mut full_c, Orientation::TopLeft, true).unwrap();
    let mut pc = open_bytes(ycbcr_contig);
    let mut ic = RgbaImage::begin(&mut pc, true).unwrap();
    ic.set_col_offset(1);
    ic.set_row_offset(1);
    ic.set_req_orientation(Orientation::TopLeft);
    let mut sub_c = vec![0u32; 3 * 2];
    assert!(ic.get(&mut pc, &mut sub_c, 3, 2).unwrap());
    ic.end(&mut pc);
    for row in 0..2usize {
        assert_eq!(&sub_c[row * 3..(row + 1) * 3], &full_c[(row + 1) * 6 + 1..(row + 1) * 6 + 4]);
    }

    let ycbcr_sep = build_doc(|p| {
        set_base_stripped(p, 6, 4, 8, 3, tags::PHOTOMETRIC_YCBCR, tags::PLANARCONFIG_SEPARATE, 4);
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2])).unwrap();
        p.write_raw_strip(0, &(0..24u8).map(|i| 100 + i * 3).collect::<Vec<_>>()).unwrap();
        p.write_raw_strip(1, &[110u8; 6]).unwrap();
        p.write_raw_strip(2, &[140u8; 6]).unwrap();
    });
    let mut py = open_bytes(ycbcr_sep);
    let mut iy = RgbaImage::begin_with_mode(&mut py, true, RgbaDecodeMode::Extended).unwrap();
    iy.set_col_offset(1);
    iy.set_row_offset(1);
    let mut ry = vec![0u32; 3 * 2];
    assert!(iy.get(&mut py, &mut ry, 3, 2).unwrap());
    iy.end(&mut py);
    assert_ne!(ry[0], 0);

    // 2. Extended 8-bit & 16-bit separate gray (MINISWHITE & MINISBLACK, with alpha, map=None, legacy 2-plane)
    for photo in [tags::PHOTOMETRIC_MINISBLACK, tags::PHOTOMETRIC_MINISWHITE] {
        for bps in [8u16, 16] {
            for extra in [None, Some(tags::EXTRASAMPLE_UNASSALPHA)] {
                let spp = if extra.is_some() { 2 } else { 1 };
                let planar = tags::PLANARCONFIG_SEPARATE;
                let doc = build_doc(|p| {
                    set_base_stripped(p, 2, 1, bps, spp, photo, planar, 1);
                    if let Some(ex) = extra {
                        p.set_field(tags::TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![ex]))
                            .unwrap();
                    }
                    if bps == 8 {
                        p.write_encoded_strip(0, &[0u8, 255]).unwrap();
                        if spp == 2 {
                            p.write_encoded_strip(1, &[255u8, 128]).unwrap();
                        }
                    } else {
                        let mut g = Vec::new();
                        g.extend_from_slice(&0u16.to_ne_bytes());
                        g.extend_from_slice(&u16::MAX.to_ne_bytes());
                        p.write_encoded_strip(0, &g).unwrap();
                        if spp == 2 {
                            let mut a = Vec::new();
                            a.extend_from_slice(&u16::MAX.to_ne_bytes());
                            a.extend_from_slice(&32768u16.to_ne_bytes());
                            p.write_encoded_strip(1, &a).unwrap();
                        }
                    }
                });
                let mut gp = open_bytes(doc);
                let mut gi =
                    RgbaImage::begin_with_mode(&mut gp, true, RgbaDecodeMode::Extended).unwrap();
                let mut gr = vec![0u32; 2];
                assert!(gi.get(&mut gp, &mut gr, 2, 1).unwrap());
                gi.end(&mut gp);
                let expected0 = if photo == tags::PHOTOMETRIC_MINISWHITE { 255 } else { 0 };
                assert_eq!(rgba_get_r(gr[0]), expected0);
            }
        }
    }

    // Direct Extended 8/16-bit separate gray with luts.map = None + legacy (gray, alpha, &[], &[]) + LibTiff 4-bit Err
    let mut base_p = open_bytes(build_doc(|p| {
        set_base_stripped(p, 2, 1, 8, 1, tags::PHOTOMETRIC_MINISBLACK, 1, 1);
        p.write_encoded_strip(0, &[0u8, 255]).unwrap();
    }));
    let base_img = RgbaImage::begin(&mut base_p, true).unwrap();
    let meta_ext_gw = RgbaImageMeta {
        width: 2,
        height: 1,
        bitspersample: 8,
        samplesperpixel: 2,
        photometric: tags::PHOTOMETRIC_MINISWHITE,
        effective_photometric: tags::PHOTOMETRIC_MINISWHITE,
        alpha: AlphaKind::None,
        mode: RgbaDecodeMode::Extended,
        ..*base_img.meta()
    };
    let rect2 = PutRect {
        x: 0,
        y: 0,
        w: 2,
        h: 1,
        fromskew: 0,
        toskew: 0,
        base_index: 0,
    };
    let luts_empty = RgbaLuts::default();
    let mut rbuf2 = [0u32; 2];
    put_separate_default(
        &PutContext {
            meta: &meta_ext_gw,
            luts: &luts_empty,
            src_offset_bytes: 0,
            src_bit_offset: 0,
            src_mcu_offset: [0, 0],
            source_row: 0,
            raster_row: 0,
            effective_photometric: tags::PHOTOMETRIC_MINISWHITE,
            effective_bps: 8,
            effective_spp: 2,
            flip: OrientFlip::default(),
        },
        &mut rbuf2,
        rect2,
        SeparatePlanes {
            p0: &[10, 20],
            p1: &[],
            p2: &[],
            p3: &[],
        },
    )
    .unwrap();
    assert_eq!(rbuf2[0], rgba_pack(245, 245, 245, 255));

    // Legacy 2-plane (gray, alpha, &[], &[]) + LibTiff 4-bit separate gray error
    let luts_16_ua = RgbaLuts {
        bitdepth_16_to_8: Some(Cow::Borrowed(crate::types::cached_bitdepth_16_to_8())),
        ua_to_aa: Some(Cow::Borrowed(crate::types::cached_ua_to_aa())),
        ..Default::default()
    };
    let meta_leg = RgbaImageMeta {
        alpha: AlphaKind::Unassociated,
        mode: RgbaDecodeMode::Extended,
        ..*base_img.meta()
    };
    put_separate_default(
        &PutContext {
            meta: &meta_leg,
            luts: &luts_16_ua,
            src_offset_bytes: 0,
            src_bit_offset: 0,
            src_mcu_offset: [0, 0],
            source_row: 0,
            raster_row: 0,
            effective_photometric: tags::PHOTOMETRIC_MINISBLACK,
            effective_bps: 8,
            effective_spp: 2,
            flip: OrientFlip::default(),
        },
        &mut rbuf2,
        rect2,
        SeparatePlanes {
            p0: &[200, 100],
            p1: &[128, 255],
            p2: &[],
            p3: &[],
        },
    )
    .unwrap();
    let meta_lt4 = RgbaImageMeta {
        mode: RgbaDecodeMode::LibTiff,
        ..meta_ext_gw
    };
    assert!(put_separate_default(
        &PutContext {
            meta: &meta_lt4,
            luts: &luts_empty,
            src_offset_bytes: 0,
            src_bit_offset: 0,
            src_mcu_offset: [0, 0],
            source_row: 0,
            raster_row: 0,
            effective_photometric: tags::PHOTOMETRIC_MINISBLACK,
            effective_bps: 4,
            effective_spp: 2,
            flip: OrientFlip::default(),
        },
        &mut rbuf2,
        rect2,
        SeparatePlanes {
            p0: &[0xFF],
            p1: &[0xFF],
            p2: &[],
            p3: &[],
        },
    )
    .is_err());

    // 3. Helper / method / error-path checks in types.rs, put_contig.rs, put_separate.rs
    assert_eq!(AlphaKind::None.as_u16(), 0);
    assert_eq!(Orientation::TopLeft.as_u16(), 1);
    assert_eq!(tiff_pack(1, 2, 3, 4), rgba_pack(1, 2, 3, 4));
    assert!(build_bw_maps(3, tags::PHOTOMETRIC_MINISBLACK).1.is_none());
    assert!(build_palette_maps(3, &[0; 8], &[0; 8], &[0; 8]).3.is_none());
    assert!(build_palette_maps(16, &vec![0u16; 65536], &vec![0u16; 65536], &vec![0u16; 65536]).3.is_none());
    let row_slice = rect2.dst_row_mut(&mut rbuf2, 0);
    assert_eq!(row_slice.len(), 2);

    // put_packed_lut bps=3 + 16-bit contig gray with bw_map: None (MINISWHITE & MINISBLACK)
    let c_ctx = PutContext {
        meta: &meta_ext_gw,
        luts: &luts_empty,
        src_offset_bytes: 0,
        src_bit_offset: 0,
        src_mcu_offset: [0, 0],
        source_row: 0,
        raster_row: 0,
        effective_photometric: tags::PHOTOMETRIC_MINISWHITE,
        effective_bps: 16,
        effective_spp: 1,
        flip: OrientFlip::default(),
    };
    assert!(crate::put_contig::put_packed_lut(
        &PutContext { effective_bps: 3, ..c_ctx },
        &mut rbuf2,
        rect2,
        &[0; 8],
        &vec![0u32; 256],
    )
    .is_err());
    let g16_bytes: Vec<u8> = [0x0000u16, 0xFF00u16]
        .iter()
        .flat_map(|v| v.to_ne_bytes())
        .collect();
    put_contig_default(&c_ctx, &mut rbuf2, rect2, &g16_bytes).unwrap();
    assert_eq!(rbuf2[0], rgba_pack(255, 255, 255, 255));
    assert_eq!(rbuf2[1], rgba_pack(0, 0, 0, 255));

    // Invalid spp, invalid YCbCr bps/hs=0/x_off, invalid CMYK/Lab bps
    for (photo, bps, spp) in [
        (tags::PHOTOMETRIC_MINISBLACK, 8u16, 0u16),
        (tags::PHOTOMETRIC_PALETTE, 8, 0),
        (tags::PHOTOMETRIC_RGB, 8, 2),
        (tags::PHOTOMETRIC_SEPARATED, 8, 3),
        (tags::PHOTOMETRIC_CIELAB, 8, 2),
        (tags::PHOTOMETRIC_SEPARATED, 24, 4),
        (tags::PHOTOMETRIC_YCBCR, 16, 3),
    ] {
        let c_bad = PutContext {
            effective_photometric: photo,
            effective_bps: bps,
            effective_spp: spp,
            ..c_ctx
        };
        assert!(put_contig_default(&c_bad, &mut rbuf2, rect2, &[0u8; 32]).is_err());
        if photo != tags::PHOTOMETRIC_PALETTE {
            assert!(put_separate_default(
                &c_bad,
                &mut rbuf2,
                rect2,
                SeparatePlanes {
                    p0: &[0u8; 32],
                    p1: &[0u8; 32],
                    p2: &[0u8; 32],
                    p3: &[0u8; 32],
                },
            )
            .is_err());
        }
    }
    let m_ybad0 = RgbaImageMeta { ycbcr_subsampling: [0, 2], ..meta_ext_gw };
    assert!(put_separate_default(
        &PutContext {
            meta: &m_ybad0,
            effective_photometric: tags::PHOTOMETRIC_YCBCR,
            effective_bps: 8,
            effective_spp: 3,
            ..c_ctx
        },
        &mut rbuf2,
        rect2,
        SeparatePlanes { p0: &[0; 8], p1: &[0; 8], p2: &[0; 8], p3: &[] },
    )
    .is_err());
    assert!(put_separate_default(
        &PutContext {
            effective_photometric: tags::PHOTOMETRIC_YCBCR,
            effective_bps: 8,
            effective_spp: 3,
            src_mcu_offset: [3, 0],
            ..c_ctx
        },
        &mut rbuf2,
        rect2,
        SeparatePlanes { p0: &[0; 8], p1: &[0; 8], p2: &[0; 8], p3: &[] },
    )
    .is_err());
    base_img.end(&mut base_p);

    // 4. validate.rs missing branches: CCITT missing Photometric fallback, 3-ch RGB fallback,
    // SampleFormat=99, LibTiff sep 4-bit gray & RGB Rejections, ExtraSamples=99, WhitePoint=Ascii,
    // 16-bit palette <256 8-bit entries, palette OOM rollback, and r+ JPEG/SGILOG None-to-None restore
    {
        let mut p_ccitt = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
        p_ccitt.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
        p_ccitt.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2])).unwrap();
        p_ccitt.set_field(tags::TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2])).unwrap();
        p_ccitt
            .set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_CCITTFAX4]))
            .unwrap();
        let ic = RgbaImage::begin(&mut p_ccitt, true).unwrap();
        assert_eq!(ic.meta().photometric, tags::PHOTOMETRIC_MINISWHITE);
        ic.end(&mut p_ccitt);

        let mut p_rgb3 = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
        p_rgb3.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
        p_rgb3.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
        p_rgb3.set_field(tags::TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![4])).unwrap();
        p_rgb3.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
        p_rgb3.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        assert!(rgba_image_ok(&p_rgb3).is_ok());

        let mut p_sf99 = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
        set_base_stripped(&mut p_sf99, 4, 4, 8, 1, tags::PHOTOMETRIC_MINISBLACK, 1, 4);
        p_sf99.set_field(tags::TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![99])).unwrap();
        assert!(rgba_image_ok(&p_sf99).is_err());

        for photo in [tags::PHOTOMETRIC_MINISBLACK, tags::PHOTOMETRIC_RGB] {
            let spp = if photo == tags::PHOTOMETRIC_RGB { 3 } else { 2 };
            let mut p4 = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
            set_base_stripped(&mut p4, 4, 4, 4, spp, photo, tags::PLANARCONFIG_SEPARATE, 4);
            assert!(RgbaImage::begin(&mut p4, true).is_err());
        }

        let ex99 = build_doc(|p| {
            set_base_stripped(p, 2, 1, 8, 4, tags::PHOTOMETRIC_RGB, 1, 1);
            p.set_field(tags::TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![99])).unwrap();
            p.write_encoded_strip(0, &[10u8; 8]).unwrap();
        });
        let mut pex = open_bytes(ex99);
        let iex = RgbaImage::begin(&mut pex, true).unwrap();
        assert_eq!(iex.meta().alpha, AlphaKind::None);
        iex.end(&mut pex);

        let mut p_wpa = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
        set_base_stripped(&mut p_wpa, 2, 1, 8, 3, tags::PHOTOMETRIC_CIELAB, 1, 1);
        p_wpa.set_field(tags::TIFFTAG_WHITEPOINT, TagValue::Float(vec![f32::INFINITY, 0.3])).unwrap();
        assert!(RgbaImage::begin(&mut p_wpa, true).is_err());
        assert!(crate::validate::tag_value_to_f32_array::<2>(&TagValue::Rational(vec![(1, 2)])).is_none());
    }

    // 16-bit Palette with <256 8-bit entries + palette OOM rollback
    let mut cmap16_8bit = vec![0u16; 65536 * 3];
    cmap16_8bit[5] = 12;
    cmap16_8bit[65536 + 5] = 34;
    cmap16_8bit[65536 * 2 + 5] = 56;
    let pal16_8 = build_doc(|p| {
        set_base_stripped(p, 1, 1, 16, 1, tags::PHOTOMETRIC_PALETTE, 1, 1);
        p.set_field(tags::TIFFTAG_COLORMAP, TagValue::Short(cmap16_8bit)).unwrap();
        p.write_encoded_strip(0, &5u16.to_ne_bytes()).unwrap();
    });
    let mut r_p16 = vec![0u32; 1];
    let mut pipe_p16 = open_bytes(pal16_8.clone());
    let mut img_p16 =
        RgbaImage::begin_with_mode(&mut pipe_p16, true, RgbaDecodeMode::Extended).unwrap();
    assert!(img_p16.get(&mut pipe_p16, &mut r_p16, 1, 1).unwrap());
    assert_eq!(r_p16[0], rgba_pack(12, 34, 56, 255));
    img_p16.end(&mut pipe_p16);

    // 8-bit palette cumulated OOM during pal_map allocation + 16-bit palette OOM during cmap16
    let pal8_doc = build_doc(|p| {
        set_base_stripped(p, 2, 2, 8, 1, tags::PHOTOMETRIC_PALETTE, 1, 2);
        p.set_field(tags::TIFFTAG_COLORMAP, TagValue::Short(vec![300u16; 256 * 3]))
            .unwrap();
        p.write_encoded_strip(0, &[0u8; 4]).unwrap();
    });
    let (mut p_pal8_oom, _) = open_bytes_with_opts(
        pal8_doc.clone(),
        OpenOptions {
            max_single_mem_alloc: 1_000_000,
            max_cumulated_mem_alloc: 100_000,
            warn_about_unknown_tags: false,
        },
    );
    let head8_a = 100_000 - p_pal8_oom.tracker().current_cumulated() - 600;
    p_pal8_oom.tracker_mut().record_alloc(head8_a as isize, "test").unwrap();
    let before8 = p_pal8_oom.tracker().current_cumulated();
    assert!(RgbaImage::begin(&mut p_pal8_oom, true).is_err());
    assert_eq!(p_pal8_oom.tracker().current_cumulated(), before8);

    let (mut p_pal8_oom2, _) = open_bytes_with_opts(
        pal8_doc,
        OpenOptions {
            max_single_mem_alloc: 1_000_000,
            max_cumulated_mem_alloc: 100_000,
            warn_about_unknown_tags: false,
        },
    );
    let head8_b = 100_000 - p_pal8_oom2.tracker().current_cumulated() - 900;
    p_pal8_oom2.tracker_mut().record_alloc(head8_b as isize, "test").unwrap();
    let before8_b = p_pal8_oom2.tracker().current_cumulated();
    assert!(RgbaImage::begin(&mut p_pal8_oom2, true).is_err());
    assert_eq!(p_pal8_oom2.tracker().current_cumulated(), before8_b);

    let (mut p_pal16_oom, _) = open_bytes_with_opts(
        pal16_8,
        OpenOptions {
            max_single_mem_alloc: 2_000_000,
            max_cumulated_mem_alloc: 2_000_000,
            warn_about_unknown_tags: false,
        },
    );
    let head16 = 2_000_000 - p_pal16_oom.tracker().current_cumulated() - 200_000;
    p_pal16_oom.tracker_mut().record_alloc(head16 as isize, "test").unwrap();
    let before16 = p_pal16_oom.tracker().current_cumulated();
    assert!(RgbaImage::begin_with_mode(&mut p_pal16_oom, true, RgbaDecodeMode::Extended).is_err());
    assert_eq!(p_pal16_oom.tracker().current_cumulated(), before16);

    // r+ restore when SGILOGDATAFMT was unset (None) + JPEG YCbCr with and without JPEGCOLORMODE
    #[derive(Clone)]
    struct ArcMemIo(Arc<Mutex<MemoryIo>>);
    impl TiffIo for ArcMemIo {
        fn read_at(&mut self, o: u64, b: &mut [u8]) -> TiffResult<usize> {
            self.0.lock().unwrap().read_at(o, b)
        }
        fn write_at(&mut self, o: u64, b: &[u8]) -> TiffResult<usize> {
            self.0.lock().unwrap().write_at(o, b)
        }
        fn size(&mut self) -> TiffResult<u64> {
            self.0.lock().unwrap().size()
        }
        fn flush(&mut self) -> TiffResult<()> {
            self.0.lock().unwrap().flush()
        }
        fn seek_end(&mut self) -> TiffResult<u64> {
            self.0.lock().unwrap().seek_end()
        }
    }

    let sgilog_no_fmt = build_doc(|p| {
        set_base_stripped(p, 2, 2, 16, 3, tags::PHOTOMETRIC_LOGLUV, 1, 2);
        p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_SGILOG]))
            .unwrap();
        p.write_encoded_strip(0, &[100u8; 2 * 2 * 6]).unwrap();
    });
    let mut rp_sg = TiffPipeline::open(
        Box::new(ArcMemIo(Arc::new(Mutex::new(MemoryIo::from_vec(sgilog_no_fmt, "sg.tif"))))),
        "r+",
    )
    .unwrap();
    let sgi_before = rp_sg.get_field(tags::TIFFTAG_SGILOGDATAFMT).map(|v| v.into_owned());
    let img_sg = RgbaImage::begin(&mut rp_sg, true).unwrap();
    img_sg.end(&mut rp_sg);
    assert!(!rp_sg.doc().current_dir().is_dirty());
    assert_eq!(rp_sg.get_field(tags::TIFFTAG_SGILOGDATAFMT).map(|v| v.into_owned()), sgi_before);

    let jpeg_doc = build_doc(|p| {
        set_base_stripped(p, 8, 8, 8, 3, tags::PHOTOMETRIC_YCBCR, 1, 8);
        p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_JPEG]))
            .unwrap();
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2]))
            .unwrap();
        p.set_field(tags::TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![tags::JPEGCOLORMODE_RGB]))
            .unwrap();
        p.write_encoded_strip(0, &[128u8; 8 * 8 * 3]).unwrap();
    });
    let mut rp_jpg = TiffPipeline::open(
        Box::new(ArcMemIo(Arc::new(Mutex::new(MemoryIo::from_vec(jpeg_doc, "jpg.tif"))))),
        "r+",
    )
    .unwrap();
    let jpg_before = rp_jpg.get_field(tags::TIFFTAG_JPEGCOLORMODE).map(|v| v.into_owned());
    let img_jpg = RgbaImage::begin(&mut rp_jpg, true).unwrap();
    assert_eq!(img_jpg.effective_photometric(), tags::PHOTOMETRIC_RGB);
    img_jpg.end(&mut rp_jpg);
    assert!(!rp_jpg.doc().current_dir().is_dirty());
    assert_eq!(rp_jpg.get_field(tags::TIFFTAG_JPEGCOLORMODE).map(|v| v.into_owned()), jpg_before);

    // 5. Mock CompressionCodec covering SGILOGDATAFMT_8BIT non-8bit failure + JPEGCOLORMODE_RGB Err fallback
    #[derive(Clone)]
    struct StubCodec {
        scheme: u16,
        accept_sgi: bool,
    }
    impl CompressionCodec for StubCodec {
        fn scheme(&self) -> u16 {
            self.scheme
        }
        fn name(&self) -> &str {
            "stub"
        }
        fn vset_field(&mut self, tag: u32, _val: CodecFieldVal) -> TiffResult<bool> {
            if self.accept_sgi && tag == tags::TIFFTAG_SGILOGDATAFMT {
                Ok(true)
            } else {
                Err(TiffError::Unsupported("reject pseudo".into()))
            }
        }
        fn decode_chunk(&mut self, _i: &[u8], _o: &mut [u8], _c: &ChunkInfo, _t: &mut AllocTracker) -> TiffResult<usize> {
            Ok(0)
        }
        fn encode_chunk(&mut self, _i: &[u8], _o: &mut Vec<u8>, _c: &ChunkInfo, _t: &mut AllocTracker) -> TiffResult<()> {
            Ok(())
        }
        fn clone_codec(&self) -> Box<dyn CompressionCodec> {
            Box::new(self.clone())
        }
    }

    let make_stub_reg = || {
        let reg = CodecRegistry::empty();
        reg.register_builder(tags::COMPRESSION_JPEG, "jpeg-stub", || {
            Box::new(StubCodec { scheme: tags::COMPRESSION_JPEG, accept_sgi: false })
        });
        reg.register_builder(tags::COMPRESSION_SGILOG, "sgi-stub", || {
            Box::new(StubCodec { scheme: tags::COMPRESSION_SGILOG, accept_sgi: true })
        });
        reg
    };

    let mut p_m1 = TiffPipeline::open_with_options(
        Box::new(MemoryIo::read_only(
            build_doc(|p| {
                set_base_stripped(p, 2, 2, 16, 3, tags::PHOTOMETRIC_YCBCR, 1, 2);
                p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_JPEG]))
                    .unwrap();
                p.write_raw_strip(0, &[0u8; 24]).unwrap();
            }),
            "mock_jpg16.tif",
        )),
        "r",
        OpenOptions::default(),
        Arc::new(CaptureDiag::default()),
        make_stub_reg(),
    )
    .unwrap();
    assert!(RgbaImage::begin(&mut p_m1, true).is_err());

    let mut p_m3 = TiffPipeline::open_with_options(
        Box::new(MemoryIo::read_only(
            build_doc(|p| {
                set_base_stripped(p, 4, 4, 8, 3, tags::PHOTOMETRIC_YCBCR, 1, 4);
                p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_JPEG]))
                    .unwrap();
                p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2]))
                    .unwrap();
                p.write_raw_strip(0, &[0u8; 24]).unwrap();
            }),
            "mock_jpg8.tif",
        )),
        "r",
        OpenOptions::default(),
        Arc::new(CaptureDiag::default()),
        make_stub_reg(),
    )
    .unwrap();
    let i_m3 = RgbaImage::begin(&mut p_m3, true).unwrap();
    assert_eq!(i_m3.effective_photometric(), tags::PHOTOMETRIC_YCBCR);
    i_m3.end(&mut p_m3);

    let mut p_m2 = TiffPipeline::open_with_options(
        Box::new(MemoryIo::read_only(
            build_doc(|p| {
                set_base_stripped(p, 2, 2, 16, 3, tags::PHOTOMETRIC_LOGLUV, 1, 2);
                p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_SGILOG]))
                    .unwrap();
                p.write_raw_strip(0, &[0u8; 24]).unwrap();
            }),
            "mock_sgi.tif",
        )),
        "r",
        OpenOptions::default(),
        Arc::new(CaptureDiag::default()),
        make_stub_reg(),
    )
    .unwrap();
    assert!(RgbaImage::begin(&mut p_m2, true).is_err());

    // 6. engine.rs: slice_from offset >= end on short separate chunk with col_offset > 0 & overflow checks
    let short_sep = build_doc(|p| {
        set_base_stripped(p, 4, 2, 8, 3, tags::PHOTOMETRIC_RGB, tags::PLANARCONFIG_SEPARATE, 2);
        p.write_raw_strip(0, &[1u8; 1]).unwrap();
        p.write_raw_strip(1, &[2u8; 1]).unwrap();
        p.write_raw_strip(2, &[3u8; 1]).unwrap();
    });
    let mut pss = open_bytes(short_sep);
    let mut iss = RgbaImage::begin(&mut pss, false).unwrap();
    iss.set_col_offset(2);
    let mut rss = [0u32; 4];
    assert!(iss.get(&mut pss, &mut rss, 2, 2).unwrap());
    assert!(iss.had_nonfatal_error());
    iss.end(&mut pss);
}

#[test]
fn test_wave5c_error_and_branch_coverage() {
    use crate::put_contig::put_packed_lut;
    use crate::types::{
        build_bw_maps, try_alloc_tracked_vec, try_build_bw_maps, PutContext, PutRect, RgbaLuts,
        SeparatePlanes,
    };
    use tiff_core::color::{CieLabToRgb, TiffDisplay, YCbCrToRgb};

    // 1. types.rs: build_bw_maps(16), try_build_bw_maps errors/rollback, try_alloc_tracked_vec, PutRect bounds
    let (m16, bw16) = build_bw_maps(16, tags::PHOTOMETRIC_MINISBLACK);
    assert_eq!(m16.len(), 256);
    assert_eq!(bw16.as_ref().map(Vec::len), Some(256));

    let mut tr_unlim = tiff_core::alloc::AllocTracker::new(&OpenOptions::default());
    assert!(try_build_bw_maps(3, tags::PHOTOMETRIC_MINISBLACK, &mut tr_unlim).is_err());
    assert!(try_alloc_tracked_vec::<u32>(&mut tr_unlim, usize::MAX, 0, "t").is_err());
    assert!(try_alloc_tracked_vec::<u8>(&mut tr_unlim, usize::MAX, 0, "t").is_err());
    let mut tr_lim1 =
        tiff_core::alloc::AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(100));
    assert!(try_build_bw_maps(8, tags::PHOTOMETRIC_MINISBLACK, &mut tr_lim1).is_err());
    let mut tr_lim2 =
        tiff_core::alloc::AllocTracker::new(&OpenOptions::new().with_max_cumulated_mem_alloc(300));
    assert!(try_build_bw_maps(8, tags::PHOTOMETRIC_MINISBLACK, &mut tr_lim2).is_err());
    assert_eq!(tr_lim2.current_cumulated(), 0);

    let r_empty = PutRect {
        x: 0,
        y: 0,
        w: 2,
        h: 0,
        fromskew: 0,
        toskew: 0,
        base_index: 0,
    };
    let mut empty_dst = [];
    let _ = r_empty.prepare_dst(&mut empty_dst).unwrap();

    let mut small_dst = [0u32; 2];
    let r_base_ovf = PutRect {
        x: 0,
        y: 0,
        w: 1,
        h: 2,
        fromskew: 0,
        toskew: 0,
        base_index: usize::MAX,
    };
    assert!(r_base_ovf.prepare_dst(&mut small_dst).is_err());
    assert!(r_base_ovf.try_dst_row_mut(&mut small_dst, 0).is_err());
    let r_short_dst = PutRect {
        x: 0,
        y: 0,
        w: 4,
        h: 1,
        fromskew: 0,
        toskew: 0,
        base_index: 0,
    };
    assert!(r_short_dst.prepare_dst(&mut small_dst).is_err());
    assert!(r_short_dst.try_dst_row_mut(&mut small_dst, 0).is_err());

    // 2. engine.rs: checked arithmetic, alloc_tracked, get need_pixels overflow, raw YCbCr read errors & slice_from
    assert!(crate::engine::checked_u32_mul(u32::MAX, 2).is_err());
    assert!(crate::engine::checked_u32_add(u32::MAX, 1).is_err());
    assert!(crate::engine::checked_usize_mul(usize::MAX, 2, "t").is_err());
    assert!(crate::engine::checked_i32_offset(u32::MAX, "t").is_err());
    assert!(crate::engine::alloc_tracked(&mut tr_unlim, u64::MAX, "t").is_err());

    let tiny_rgb = build_doc(|p| {
        set_base_stripped(p, 1, 1, 8, 3, tags::PHOTOMETRIC_RGB, tags::PLANARCONFIG_CONTIG, 1);
        p.write_raw_strip(0, &[10, 20, 30]).unwrap();
    });
    let mut p_tiny = open_bytes(tiny_rgb);
    let mut i_tiny = RgbaImage::begin(&mut p_tiny, true).unwrap();
    let mut r_tiny = [0u32; 1];
    assert!(i_tiny.get(&mut p_tiny, &mut r_tiny, u32::MAX, u32::MAX).is_err());
    i_tiny.end(&mut p_tiny);

    // Raw YCbCr short strip + col_offset=2 -> hits slice_from offset >= end (&[])
    let short_raw_ycbcr = build_doc(|p| {
        set_base_stripped(p, 4, 2, 8, 3, tags::PHOTOMETRIC_YCBCR, tags::PLANARCONFIG_CONTIG, 2);
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2]))
            .unwrap();
        p.write_raw_strip(0, &[0x80u8; 1]).unwrap();
    });
    let mut p_ry = open_bytes(short_raw_ycbcr);
    let mut i_ry = RgbaImage::begin(&mut p_ry, false).unwrap();
    i_ry.set_col_offset(2);
    let mut r_ry = [0u32; 4];
    assert!(i_ry.get(&mut p_ry, &mut r_ry, 2, 2).unwrap());
    assert!(i_ry.had_nonfatal_error());
    i_ry.end(&mut p_ry);

    // Corrupt raw YCbCr strip & tile with stop_on_error=true -> hits read_raw_strip/tile error arms
    struct ToggleFailIo {
        data: Vec<u8>,
        fail: Arc<std::sync::atomic::AtomicBool>,
    }
    impl TiffIo for ToggleFailIo {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
            if self.fail.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(TiffError::Io {
                    kind: std::io::ErrorKind::UnexpectedEof,
                    message: "injected strip/tile read failure".into(),
                });
            }
            let off = offset as usize;
            if off >= self.data.len() {
                return Ok(0);
            }
            let n = buf.len().min(self.data.len() - off);
            buf[..n].copy_from_slice(&self.data[off..off + n]);
            Ok(n)
        }
        fn write_at(&mut self, _o: u64, _b: &[u8]) -> TiffResult<usize> {
            Ok(0)
        }
        fn size(&mut self) -> TiffResult<u64> {
            Ok(self.data.len() as u64)
        }
        fn flush(&mut self) -> TiffResult<()> {
            Ok(())
        }
        fn seek_end(&mut self) -> TiffResult<u64> {
            Ok(self.data.len() as u64)
        }
    }

    let raw_ycbcr_strip_doc = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 3, tags::PHOTOMETRIC_YCBCR, tags::PLANARCONFIG_CONTIG, 4);
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2]))
            .unwrap();
        p.write_raw_strip(0, &[0x80u8; 24]).unwrap();
    });
    let fail_s = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut p_trs = TiffPipeline::open_with_options(
        Box::new(ToggleFailIo { data: raw_ycbcr_strip_doc, fail: Arc::clone(&fail_s) }),
        "r",
        OpenOptions::default(),
        Arc::new(CaptureDiag::default()),
        CodecRegistry::default(),
    )
    .unwrap();
    let mut i_trs = RgbaImage::begin(&mut p_trs, true).unwrap();
    fail_s.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut r_trs = [0u32; 16];
    assert!(i_trs.get(&mut p_trs, &mut r_trs, 4, 4).is_err());
    i_trs.end(&mut p_trs);

    let raw_ycbcr_tile_doc = build_doc(|p| {
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
        p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8, 8, 8])).unwrap();
        p.set_field(tags::TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![tags::PHOTOMETRIC_YCBCR])).unwrap();
        p.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![tags::PLANARCONFIG_CONTIG])).unwrap();
        p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_NONE])).unwrap();
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2])).unwrap();
        p.set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
        p.write_raw_tile(0, &[0x80u8; 384]).unwrap();
    });
    let fail_t = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut p_trt = TiffPipeline::open_with_options(
        Box::new(ToggleFailIo { data: raw_ycbcr_tile_doc, fail: Arc::clone(&fail_t) }),
        "r",
        OpenOptions::default(),
        Arc::new(CaptureDiag::default()),
        CodecRegistry::default(),
    )
    .unwrap();
    let mut i_trt = RgbaImage::begin(&mut p_trt, true).unwrap();
    fail_t.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut r_trt = [0u32; 256];
    assert!(i_trt.get(&mut p_trt, &mut r_trt, 16, 16).is_err());
    i_trt.end(&mut p_trt);

    // 3. put_separate.rs: 16-bit separate gray spp=2 without ExtraSamples in Extended mode -> hits alpha=0xff fallback
    let sep_gray16_no_alpha = build_doc(|p| {
        set_base_stripped(p, 2, 1, 16, 2, tags::PHOTOMETRIC_MINISBLACK, tags::PLANARCONFIG_SEPARATE, 1);
        p.write_raw_strip(0, &0x8000u16.to_ne_bytes().repeat(2)).unwrap();
        p.write_raw_strip(1, &[0u8; 4]).unwrap();
    });
    let mut p_sg = open_bytes(sep_gray16_no_alpha);
    let mut i_sg = RgbaImage::begin_with_mode(&mut p_sg, true, RgbaDecodeMode::Extended).unwrap();
    let mut r_sg = [0u32; 2];
    assert!(i_sg.get(&mut p_sg, &mut r_sg, 2, 1).unwrap());
    assert_eq!(r_sg[0] >> 24, 0xff);
    i_sg.end(&mut p_sg);

    // 4. Systematic kernel error paths across put_contig_default and put_separate_default
    let base_meta = |photometric, bps, spp, alpha, is_contig| RgbaImageMeta {
        width: 4,
        height: 4,
        bitspersample: bps,
        samplesperpixel: spp,
        sampleformat: tags::SAMPLEFORMAT_UINT,
        photometric,
        effective_photometric: photometric,
        source_photometric: photometric,
        compression: tags::COMPRESSION_NONE,
        planarconfig: if is_contig { tags::PLANARCONFIG_CONTIG } else { tags::PLANARCONFIG_SEPARATE },
        orientation: Orientation::TopLeft,
        req_orientation: Orientation::TopLeft,
        alpha,
        is_contig,
        stop_on_error: true,
        mode: RgbaDecodeMode::Extended,
        row_offset: 0,
        col_offset: 0,
        ycbcr_subsampling: [2, 2],
        dot_range: [0, 255],
    };
    let mut full_luts = RgbaLuts::default();
    let (map8, bw8) = build_bw_maps(8, tags::PHOTOMETRIC_MINISBLACK);
    full_luts.map = Some(map8);
    full_luts.bw_map = bw8;
    full_luts.pal_map = Some(vec![0xff00_0000; 256]);
    full_luts.red_cmap = Some(vec![0; 256]);
    full_luts.green_cmap = Some(vec![0; 256]);
    full_luts.blue_cmap = Some(vec![0; 256]);
    full_luts.cmap16 = Some([vec![0; 65536], vec![0; 65536], vec![0; 65536]]);
    full_luts.ua_to_aa = Some(Cow::Owned(vec![0; 65536]));
    full_luts.bitdepth_16_to_8 = Some(Cow::Owned(vec![0; 65536]));
    full_luts.ycbcr_to_rgb = Some(Box::new(
        YCbCrToRgb::init(&[0.299, 0.587, 0.114], &[0.0, 255.0, 128.0, 255.0, 128.0, 255.0]).unwrap(),
    ));
    full_luts.cielab_to_rgb =
        Some(Box::new(CieLabToRgb::init(&TiffDisplay::srgb(), &[0.9642, 1.0, 0.8249]).unwrap()));

    let mk_ctx = |meta: &'static RgbaImageMeta, luts: &'static RgbaLuts| -> () { let _ = (meta, luts); };
    let _ = mk_ctx;

    let rect_ok = PutRect { x: 0, y: 0, w: 2, h: 2, fromskew: 0, toskew: 0, base_index: 0 };
    let rect_skew_ovf = PutRect { x: 0, y: 0, w: 2, h: 2, fromskew: i64::MAX, toskew: 0, base_index: 0 };
    let mut dst_ok = [0u32; 4];
    let mut dst_short = [0u32; 1];

    // Contig unsupported bps branches + put_packed_lut errors
    for &(phot, bps, spp) in &[
        (tags::PHOTOMETRIC_RGB, 3u16, 3u16),
        (tags::PHOTOMETRIC_SEPARATED, 4, 4),
        (tags::PHOTOMETRIC_CIELAB, 4, 3),
    ] {
        let meta = base_meta(phot, bps, spp, AlphaKind::None, true);
        let ctx = PutContext {
            meta: &meta,
            luts: &full_luts,
            src_offset_bytes: 0,
            src_bit_offset: 0,
            src_mcu_offset: [0, 0],
            source_row: 0,
            raster_row: 0,
            effective_photometric: phot,
            effective_bps: bps,
            effective_spp: spp,
            flip: OrientFlip::default(),
        };
        assert!(put_contig_default(&ctx, &mut dst_ok, rect_ok, &[0u8; 64]).is_err());
    }
    let m_lut_bad = base_meta(tags::PHOTOMETRIC_MINISBLACK, 3, 1, AlphaKind::None, true);
    let c_lut_bad = PutContext {
        meta: &m_lut_bad, luts: &full_luts, src_offset_bytes: 0, src_bit_offset: 0,
        src_mcu_offset: [0, 0], source_row: 0, raster_row: 0,
        effective_photometric: tags::PHOTOMETRIC_MINISBLACK, effective_bps: 3, effective_spp: 1,
        flip: OrientFlip::default(),
    };
    assert!(put_packed_lut(&c_lut_bad, &mut dst_ok, rect_ok, &[0u8; 16], &[0; 256]).is_err());
    let m_lut_4 = base_meta(tags::PHOTOMETRIC_MINISBLACK, 4, 1, AlphaKind::None, true);
    let c_lut_4 = PutContext {
        meta: &m_lut_4, luts: &full_luts, src_offset_bytes: 0, src_bit_offset: 0,
        src_mcu_offset: [0, 0], source_row: 0, raster_row: 0,
        effective_photometric: tags::PHOTOMETRIC_MINISBLACK, effective_bps: 4, effective_spp: 1,
        flip: OrientFlip::default(),
    };
    assert!(put_packed_lut(&c_lut_4, &mut dst_ok, rect_ok, &[0u8; 16], &[0; 10]).is_err());
    assert!(put_packed_lut(&c_lut_4, &mut dst_ok, rect_skew_ovf, &[0u8; 16], &[0; 512]).is_err());
    assert!(put_packed_lut(&c_lut_4, &mut dst_ok, rect_ok, &[], &[0; 512]).is_err());
    assert!(put_packed_lut(&c_lut_4, &mut dst_short, rect_ok, &[0u8; 16], &[0; 512]).is_err());
    let mut c_lut_bad_bit = c_lut_4;
    c_lut_bad_bit.src_bit_offset = 1;
    assert!(put_packed_lut(&c_lut_bad_bit, &mut dst_ok, rect_ok, &[0u8; 16], &[0; 512]).is_err());
    let m_lut_8 = base_meta(tags::PHOTOMETRIC_MINISBLACK, 8, 1, AlphaKind::None, true);
    let c_lut_8 = PutContext {
        meta: &m_lut_8, luts: &full_luts, src_offset_bytes: 0, src_bit_offset: 0,
        src_mcu_offset: [0, 0], source_row: 0, raster_row: 0,
        effective_photometric: tags::PHOTOMETRIC_MINISBLACK, effective_bps: 8, effective_spp: 1,
        flip: OrientFlip::default(),
    };
    assert!(put_packed_lut(&c_lut_8, &mut dst_short, rect_ok, &[0u8; 16], &[0; 256]).is_err());

    // Sweep contig error variants (skew overflow, truncated src, short raster)
    let contig_cases = [
        (tags::PHOTOMETRIC_MINISBLACK, 4u16, 2u16, AlphaKind::Unassociated),
        (tags::PHOTOMETRIC_MINISBLACK, 8, 2, AlphaKind::Unassociated),
        (tags::PHOTOMETRIC_MINISBLACK, 16, 2, AlphaKind::Unassociated),
        (tags::PHOTOMETRIC_MINISBLACK, 32, 2, AlphaKind::Unassociated),
        (tags::PHOTOMETRIC_PALETTE, 8, 2, AlphaKind::Unassociated),
        (tags::PHOTOMETRIC_PALETTE, 16, 1, AlphaKind::None),
        (tags::PHOTOMETRIC_RGB, 4, 4, AlphaKind::Unassociated),
        (tags::PHOTOMETRIC_RGB, 8, 4, AlphaKind::Unassociated),
        (tags::PHOTOMETRIC_RGB, 16, 4, AlphaKind::Unassociated),
        (tags::PHOTOMETRIC_RGB, 32, 4, AlphaKind::Unassociated),
        (tags::PHOTOMETRIC_SEPARATED, 8, 4, AlphaKind::None),
        (tags::PHOTOMETRIC_SEPARATED, 16, 4, AlphaKind::None),
        (tags::PHOTOMETRIC_YCBCR, 8, 3, AlphaKind::None),
        (tags::PHOTOMETRIC_CIELAB, 8, 3, AlphaKind::None),
        (tags::PHOTOMETRIC_CIELAB, 16, 3, AlphaKind::None),
    ];
    let big_src = vec![0u8; 512];
    for &(phot, bps, spp, alpha) in &contig_cases {
        let meta = base_meta(phot, bps, spp, alpha, true);
        let ctx = PutContext {
            meta: &meta, luts: &full_luts, src_offset_bytes: 0, src_bit_offset: 0,
            src_mcu_offset: [0, 0], source_row: 0, raster_row: 0,
            effective_photometric: phot, effective_bps: bps, effective_spp: spp,
            flip: OrientFlip::default(),
        };
        assert!(put_contig_default(&ctx, &mut dst_ok, rect_skew_ovf, &big_src).is_err());
        assert!(put_contig_default(&ctx, &mut dst_ok, rect_ok, &[]).is_err());
        assert!(put_contig_default(&ctx, &mut dst_short, rect_ok, &big_src).is_err());
    }

    // Missing / short LUTs in contig kernels
    let mut bad_luts = full_luts.clone();
    bad_luts.map = Some(vec![0; 4]);
    bad_luts.bw_map = Some(vec![0; 4]);
    bad_luts.pal_map = Some(vec![0; 4]);
    bad_luts.red_cmap = Some(vec![0; 4]);
    bad_luts.green_cmap = Some(vec![0; 4]);
    bad_luts.blue_cmap = Some(vec![0; 4]);
    bad_luts.cmap16 = Some([vec![0; 4], vec![0; 65536], vec![0; 65536]]);
    bad_luts.bitdepth_16_to_8 = Some(Cow::Owned(vec![0; 4]));
    bad_luts.ua_to_aa = Some(Cow::Owned(vec![0; 4]));
    bad_luts.ycbcr_to_rgb = None;
    let luts_missing = RgbaLuts::default();
    for &(phot, bps, spp, alpha) in &[
        (tags::PHOTOMETRIC_MINISBLACK, 8, 1, AlphaKind::None),
        (tags::PHOTOMETRIC_MINISBLACK, 8, 2, AlphaKind::Associated),
        (tags::PHOTOMETRIC_MINISBLACK, 16, 2, AlphaKind::Associated),
        (tags::PHOTOMETRIC_PALETTE, 8, 1, AlphaKind::None),
        (tags::PHOTOMETRIC_PALETTE, 8, 2, AlphaKind::None),
        (tags::PHOTOMETRIC_PALETTE, 16, 1, AlphaKind::None),
        (tags::PHOTOMETRIC_RGB, 16, 3, AlphaKind::None),
        (tags::PHOTOMETRIC_RGB, 8, 4, AlphaKind::Unassociated),
        (tags::PHOTOMETRIC_YCBCR, 8, 3, AlphaKind::None),
    ] {
        let meta = base_meta(phot, bps, spp, alpha, true);
        for (li, luts) in [&bad_luts, &luts_missing].into_iter().enumerate() {
            let ctx = PutContext {
                meta: &meta, luts, src_offset_bytes: 0, src_bit_offset: 0,
                src_mcu_offset: [0, 0], source_row: 0, raster_row: 0,
                effective_photometric: phot, effective_bps: bps, effective_spp: spp,
                flip: OrientFlip::default(),
            };
            let res = put_contig_default(&ctx, &mut dst_ok, rect_ok, &big_src);
            if !(li == 1 && phot == tags::PHOTOMETRIC_MINISBLACK && spp == 2) {
                assert!(
                    res.is_err(),
                    "expected err for phot={phot} bps={bps} spp={spp} li={li}"
                );
            }
        }
    }
    // Check green/blue cmap & cmap16 channels [1],[2] short branches specifically
    for ch in 0..3 {
        let mut bl = full_luts.clone();
        match ch {
            0 => bl.green_cmap = Some(vec![0; 4]),
            1 => bl.blue_cmap = Some(vec![0; 4]),
            _ => bl.green_cmap = None,
        }
        let m_p8 = base_meta(tags::PHOTOMETRIC_PALETTE, 8, 2, AlphaKind::None, true);
        let c = PutContext {
            meta: &m_p8, luts: &bl, src_offset_bytes: 0, src_bit_offset: 0,
            src_mcu_offset: [0, 0], source_row: 0, raster_row: 0,
            effective_photometric: tags::PHOTOMETRIC_PALETTE, effective_bps: 8, effective_spp: 2,
            flip: OrientFlip::default(),
        };
        assert!(put_contig_default(&c, &mut dst_ok, rect_ok, &big_src).is_err());
    }
    for ch in 1..=2 {
        let mut bl = full_luts.clone();
        let mut cm = [vec![0; 65536], vec![0; 65536], vec![0; 65536]];
        cm[ch] = vec![0; 4];
        bl.cmap16 = Some(cm);
        let m_p16 = base_meta(tags::PHOTOMETRIC_PALETTE, 16, 1, AlphaKind::None, true);
        let c = PutContext {
            meta: &m_p16, luts: &bl, src_offset_bytes: 0, src_bit_offset: 0,
            src_mcu_offset: [0, 0], source_row: 0, raster_row: 0,
            effective_photometric: tags::PHOTOMETRIC_PALETTE, effective_bps: 16, effective_spp: 1,
            flip: OrientFlip::default(),
        };
        assert!(put_contig_default(&c, &mut dst_ok, rect_ok, &big_src).is_err());
    }

    // Sweep separate kernel error variants
    let sep_cases = [
        (tags::PHOTOMETRIC_MINISBLACK, 4u16, 2u16, AlphaKind::Unassociated),
        (tags::PHOTOMETRIC_MINISBLACK, 8, 2, AlphaKind::Unassociated),
        (tags::PHOTOMETRIC_MINISBLACK, 16, 2, AlphaKind::Unassociated),
        (tags::PHOTOMETRIC_MINISBLACK, 32, 2, AlphaKind::Unassociated),
        (tags::PHOTOMETRIC_RGB, 4, 4, AlphaKind::Unassociated),
        (tags::PHOTOMETRIC_RGB, 8, 4, AlphaKind::Unassociated),
        (tags::PHOTOMETRIC_SEPARATED, 8, 4, AlphaKind::None),
        (tags::PHOTOMETRIC_YCBCR, 8, 3, AlphaKind::None),
        (tags::PHOTOMETRIC_CIELAB, 8, 3, AlphaKind::None),
    ];
    let ok_planes = SeparatePlanes { p0: &big_src, p1: &big_src, p2: &big_src, p3: &big_src };
    let empty_planes = SeparatePlanes { p0: &[], p1: &[], p2: &[], p3: &[] };
    let short_alpha_planes = SeparatePlanes { p0: &big_src, p1: &big_src, p2: &big_src, p3: &[] };
    for &(phot, bps, spp, alpha) in &sep_cases {
        let meta = base_meta(phot, bps, spp, alpha, false);
        let ctx = PutContext {
            meta: &meta, luts: &full_luts, src_offset_bytes: 0, src_bit_offset: 0,
            src_mcu_offset: [0, 0], source_row: 0, raster_row: 0,
            effective_photometric: phot, effective_bps: bps, effective_spp: spp,
            flip: OrientFlip::default(),
        };
        assert!(put_separate_default(&ctx, &mut dst_ok, rect_skew_ovf, ok_planes).is_err());
        assert!(put_separate_default(&ctx, &mut dst_ok, rect_ok, empty_planes).is_err());
        if alpha != AlphaKind::None {
            assert!(put_separate_default(&ctx, &mut dst_ok, rect_ok, short_alpha_planes).is_err());
        }
        assert!(put_separate_default(&ctx, &mut dst_short, rect_ok, ok_planes).is_err());
        let bad_ctx = PutContext { luts: &bad_luts, ..ctx };
        let _ = put_separate_default(&bad_ctx, &mut dst_ok, rect_ok, ok_planes);
        let miss_ctx = PutContext { luts: &luts_missing, ..ctx };
        let _ = put_separate_default(&miss_ctx, &mut dst_ok, rect_ok, ok_planes);
    }
    // Check subbyte bad bit_offset on separate gray4 and rgb4
    for &(phot, spp) in &[(tags::PHOTOMETRIC_MINISBLACK, 2u16), (tags::PHOTOMETRIC_RGB, 4u16)] {
        let meta = base_meta(phot, 4, spp, AlphaKind::None, false);
        let ctx = PutContext {
            meta: &meta, luts: &full_luts, src_offset_bytes: 0, src_bit_offset: 1,
            src_mcu_offset: [0, 0], source_row: 0, raster_row: 0,
            effective_photometric: phot, effective_bps: 4, effective_spp: spp,
            flip: OrientFlip::default(),
        };
        assert!(put_separate_default(&ctx, &mut dst_ok, rect_ok, ok_planes).is_err());
    }

    // Overflow layout tests (src_stride succeeds, checked_byte/subbyte_row_layout overflows)
    assert!(crate::put_contig::checked_mul(usize::MAX, 2).is_err());
    assert!(crate::put_contig::checked_add(usize::MAX, 1).is_err());
    assert!(crate::put_contig::checked_div_ceil_8(usize::MAX).is_err());
    let rect_layout_ovf = PutRect {
        x: 0,
        y: 0,
        w: 2,
        h: u32::MAX,
        fromskew: (usize::MAX / 4) as i64,
        toskew: 0,
        base_index: 0,
    };
    assert!(put_packed_lut(&c_lut_8, &mut dst_ok, rect_layout_ovf, &big_src, &[0; 256]).is_err());
    assert!(put_packed_lut(&c_lut_4, &mut dst_ok, rect_layout_ovf, &big_src, &[0; 512]).is_err());
    for &(phot, bps, spp, alpha) in &contig_cases {
        let meta = base_meta(phot, bps, spp, alpha, true);
        let ctx = PutContext {
            meta: &meta, luts: &full_luts, src_offset_bytes: 0, src_bit_offset: 0,
            src_mcu_offset: [0, 0], source_row: 0, raster_row: 0,
            effective_photometric: phot, effective_bps: bps, effective_spp: spp,
            flip: OrientFlip::default(),
        };
        assert!(put_contig_default(&ctx, &mut dst_ok, rect_layout_ovf, &big_src).is_err());
    }
    for &(phot, bps, spp, alpha) in &sep_cases {
        let meta = base_meta(phot, bps, spp, alpha, false);
        let ctx = PutContext {
            meta: &meta, luts: &full_luts, src_offset_bytes: 0, src_bit_offset: 0,
            src_mcu_offset: [0, 0], source_row: 0, raster_row: 0,
            effective_photometric: phot, effective_bps: bps, effective_spp: spp,
            flip: OrientFlip::default(),
        };
        assert!(put_separate_default(&ctx, &mut dst_ok, rect_layout_ovf, ok_planes).is_err());
    }

    // Direct put_*_rows unsupported bps fallback + put_separate LibTIFF MINISWHITE missing pa + missing ua with valid b16
    let m_bad = base_meta(tags::PHOTOMETRIC_RGB, 3, 3, AlphaKind::None, true);
    let c_bad = PutContext {
        meta: &m_bad, luts: &full_luts, src_offset_bytes: 0, src_bit_offset: 0,
        src_mcu_offset: [0, 0], source_row: 0, raster_row: 0,
        effective_photometric: tags::PHOTOMETRIC_RGB, effective_bps: 3, effective_spp: 3,
        flip: OrientFlip::default(),
    };
    let ps_dummy = [&big_src[..], &big_src[..], &big_src[..], &[]];
    assert!(crate::put_contig::put_rgb_rows(&c_bad, &mut dst_ok, rect_ok, ps_dummy, 8, 3, AlphaKind::None).is_err());
    assert!(crate::put_contig::put_cmyk_rows(&c_bad, &mut dst_ok, rect_ok, ps_dummy, 8, 4).is_err());
    assert!(crate::put_contig::put_cielab_rows(
        &c_bad,
        &mut dst_ok,
        rect_ok,
        [&big_src[..], &big_src[..], &big_src[..]],
        8,
        3,
    )
    .is_err());

    let mut m_mw_lib = base_meta(tags::PHOTOMETRIC_MINISWHITE, 8, 2, AlphaKind::Associated, false);
    m_mw_lib.mode = RgbaDecodeMode::LibTiff;
    let c_mw_lib = PutContext {
        meta: &m_mw_lib, luts: &full_luts, src_offset_bytes: 0, src_bit_offset: 0,
        src_mcu_offset: [0, 0], source_row: 0, raster_row: 0,
        effective_photometric: tags::PHOTOMETRIC_MINISWHITE, effective_bps: 8, effective_spp: 2,
        flip: OrientFlip::default(),
    };
    assert!(put_separate_default(&c_mw_lib, &mut dst_ok, rect_ok, short_alpha_planes).is_err());

    let mut luts_no_ua = full_luts.clone();
    luts_no_ua.ua_to_aa = None;
    let m_g16_ua = base_meta(tags::PHOTOMETRIC_MINISBLACK, 16, 2, AlphaKind::Unassociated, false);
    let c_g16_ua = PutContext {
        meta: &m_g16_ua, luts: &luts_no_ua, src_offset_bytes: 0, src_bit_offset: 0,
        src_mcu_offset: [0, 0], source_row: 0, raster_row: 0,
        effective_photometric: tags::PHOTOMETRIC_MINISBLACK, effective_bps: 16, effective_spp: 2,
        flip: OrientFlip::default(),
    };
    assert!(put_separate_default(&c_g16_ua, &mut dst_ok, rect_ok, ok_planes).is_err());

    // read_rgba_strip_oriented / read_rgba_tile_oriented i32 offset bounds + compute_source_slice overflow
    assert!(read_rgba_strip_oriented(&mut p_tiny, u32::MAX, &mut r_tiny, Orientation::BotLeft, true).is_err());
    assert!(read_rgba_tile_oriented(&mut p_tiny, u32::MAX, 0, &mut r_tiny, Orientation::BotLeft, true).is_err());
    assert!(read_rgba_tile_oriented(&mut p_tiny, 0, u32::MAX, &mut r_tiny, Orientation::BotLeft, true).is_err());

    let huge_img = RgbaImage::begin(&mut p_tiny, true).unwrap();
    assert!(huge_img.compute_source_slice(u32::MAX, 0, u32::MAX).is_err());
    huge_img.end(&mut p_tiny);

    // YCbCr contig and 4-bit RGB spp=3 compute_source_slice overflows (L683, L707)
    let ycbcr_small = build_doc(|p| {
        set_base_stripped(p, 2, 2, 8, 3, tags::PHOTOMETRIC_YCBCR, tags::PLANARCONFIG_CONTIG, 2);
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2])).unwrap();
        p.write_raw_strip(0, &[0x80u8; 6]).unwrap();
    });
    let mut p_ys = open_bytes(ycbcr_small);
    let i_ys = RgbaImage::begin(&mut p_ys, true).unwrap();
    assert!(i_ys.compute_source_slice(u32::MAX, 0, u32::MAX).is_err());
    i_ys.end(&mut p_ys);

    let rgb4_small = build_doc(|p| {
        set_base_stripped(p, 2, 2, 4, 3, tags::PHOTOMETRIC_RGB, tags::PLANARCONFIG_CONTIG, 2);
        p.write_raw_strip(0, &[0u8; 6]).unwrap();
    });
    let mut p_r4 = open_bytes(rgb4_small);
    let i_r4 = RgbaImage::begin_with_mode(&mut p_r4, true, RgbaDecodeMode::Extended).unwrap();
    assert!(i_r4.compute_source_slice(u32::MAX, 0, u32::MAX).is_err());
    i_r4.end(&mut p_r4);

    // Strip/tile > i32::MAX offset checks in read_rgba_strip_oriented / read_rgba_tile_oriented
    let tall_strip = build_doc(|p| {
        set_base_stripped(p, 1, u32::MAX, 8, 3, tags::PHOTOMETRIC_RGB, tags::PLANARCONFIG_CONTIG, u32::MAX);
        p.write_raw_strip(0, &[0u8; 3]).unwrap();
    });
    let mut p_tall = open_bytes(tall_strip);
    let mut r_1 = [0u32; 1];
    assert!(read_rgba_strip_oriented(&mut p_tall, 0x8000_0000, &mut r_1, Orientation::BotLeft, true).is_err());

    let huge_tiled = build_doc(|p| {
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![0x9000_0000])).unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![0x9000_0000])).unwrap();
        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
        p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8, 8, 8])).unwrap();
        p.set_field(tags::TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![tags::PHOTOMETRIC_RGB])).unwrap();
        p.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![tags::PLANARCONFIG_CONTIG])).unwrap();
        p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_NONE])).unwrap();
        p.set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![0x5000_0000])).unwrap();
        p.set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![0x5000_0000])).unwrap();
        for t in 0..4u32 {
            p.write_raw_tile(t, &[0u8; 3]).unwrap();
        }
    });
    let mut p_ht = open_bytes(huge_tiled);
    assert!(read_rgba_tile_oriented(&mut p_ht, 0x8000_0000, 0, &mut r_1, Orientation::BotLeft, true).is_err());
    assert!(read_rgba_tile_oriented(&mut p_ht, 0, 0x8000_0000, &mut r_1, Orientation::BotLeft, true).is_err());
}

#[test]
fn test_validate_non_uniform_sample_format_slice() {
    let bytes = build_doc(|p| {
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![2]))
            .unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2]))
            .unwrap();
        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
            .unwrap();
        p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8, 8, 8]))
            .unwrap();
        p.set_field(
            tags::TIFFTAG_SAMPLEFORMAT,
            TagValue::Short(vec![tags::SAMPLEFORMAT_UINT, tags::SAMPLEFORMAT_INT, tags::SAMPLEFORMAT_UINT]),
        )
        .unwrap();
        p.set_field(
            tags::TIFFTAG_PHOTOMETRIC,
            TagValue::Short(vec![tags::PHOTOMETRIC_RGB]),
        )
        .unwrap();
        p.set_field(
            tags::TIFFTAG_PLANARCONFIG,
            TagValue::Short(vec![tags::PLANARCONFIG_CONTIG]),
        )
        .unwrap();
        p.set_field(
            tags::TIFFTAG_COMPRESSION,
            TagValue::Short(vec![tags::COMPRESSION_NONE]),
        )
        .unwrap();
        p.write_raw_strip(0, &[10_u8; 12]).unwrap();
    });
    let mut pipe = open_bytes(bytes);
    let mut raster = [0_u32; 4];
    assert!(read_rgba_image(&mut pipe, 2, 2, &mut raster, true).unwrap());
    assert_eq!(raster[0], 0xFF0A_0A0A);
}

