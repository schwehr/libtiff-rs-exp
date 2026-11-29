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
    // Missing Photometric (checked on live pipeline before write_directory)
    {
        let mut p = TiffPipeline::create(Box::new(SharedMemIo::new()), "wl").unwrap();
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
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

    // 24-bit rejected even in Extended; 32-bit Void rejected in Extended; Complex SampleFormat rejected
    for (bps, sf) in [
        (24u16, tags::SAMPLEFORMAT_UINT),
        (32, tags::SAMPLEFORMAT_VOID),
        (16, tags::SAMPLEFORMAT_COMPLEXINT),
    ] {
        let bad = build_doc(|p| {
            set_base_stripped(p, 4, 4, bps, 1, tags::PHOTOMETRIC_MINISBLACK, 1, 4);
            p.set_field(tags::TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![sf])).unwrap();
            p.write_raw_strip(0, &vec![0u8; 4 * 4 * (bps as usize / 8)]).unwrap();
        });
        assert!(rgba_image_ok_with_mode(&open_bytes(bad), RgbaDecodeMode::Extended).is_err());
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
    assert!(rgba_image_ok(&open_bytes(bad_ycbcr_small)).is_err());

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

    let pal_sep = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 1, tags::PHOTOMETRIC_PALETTE, 2, 4);
        p.set_field(tags::TIFFTAG_COLORMAP, TagValue::Short(vec![0u16; 256 * 3])).unwrap();
        p.write_raw_strip(0, &[0u8; 16]).unwrap();
    });
    assert!(RgbaImage::begin(&mut open_bytes(pal_sep), false).is_err());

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

    // Unknown orientation diagnostic & non-standard tag types for WhitePoint / YCbCr
    let odd_tags = build_doc(|p| {
        set_base_stripped(p, 4, 4, 8, 3, tags::PHOTOMETRIC_CIELAB, 1, 4);
        p.set_field(tags::TIFFTAG_ORIENTATION, TagValue::Short(vec![99])).unwrap();
        p.set_field(tags::TIFFTAG_WHITEPOINT, TagValue::Rational(vec![(1, 0), (0, 1)])).unwrap();
        p.write_encoded_strip(0, &[128u8; 48]).unwrap();
    });
    let (mut pipe_diag, diag) = open_bytes_with_opts(odd_tags, OpenOptions::default());
    let img = RgbaImage::begin(&mut pipe_diag, false).unwrap();
    assert_eq!(img.meta().orientation, Orientation::TopLeft);
    assert!(!diag.0.lock().unwrap().is_empty());

    // Missing ColorMap warning on 1-bit & 16-bit palette (Extended)
    let pal1_nocmap = build_doc(|p| {
        set_base_stripped(p, 8, 2, 1, 1, tags::PHOTOMETRIC_PALETTE, 1, 2);
        p.write_encoded_strip(0, &[0xAAu8, 0x55u8]).unwrap();
    });
    let mut img1 = RgbaImage::begin(&mut open_bytes(pal1_nocmap.clone()), false).unwrap();
    let mut r1 = vec![0u32; 16];
    assert!(img1.get(&mut open_bytes(pal1_nocmap), &mut r1, 8, 2).unwrap());
    assert_eq!(rgba_get_r(r1[8]), 255);
    assert_eq!(rgba_get_r(r1[9]), 0);

    let pal16_nocmap = build_doc(|p| {
        set_base_stripped(p, 2, 2, 16, 1, tags::PHOTOMETRIC_PALETTE, 1, 2);
        let mut d = Vec::new();
        for v in [0u16, 65535, 32768, 1000] {
            d.extend_from_slice(&v.to_ne_bytes());
        }
        p.write_encoded_strip(0, &d).unwrap();
    });
    let mut pipe_p16 = open_bytes(pal16_nocmap);
    let mut img16 =
        RgbaImage::begin_with_mode(&mut pipe_p16, false, RgbaDecodeMode::Extended).unwrap();
    let mut r16 = vec![0u32; 4];
    assert!(img16.get(&mut pipe_p16, &mut r16, 2, 2).unwrap());
    assert_eq!(r16[2], rgba_pack(0, 0, 0, 255));
    assert_eq!(r16[3], rgba_pack(255, 255, 255, 255));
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

        // 32-bit Gray MINISWHITE + alpha
        let g32 = build_doc(|p| {
            set_base_stripped(p, 2, 1, 32, 2, tags::PHOTOMETRIC_MINISWHITE, planar, 1);
            p.set_field(tags::TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![sf])).unwrap();
            p.set_field(tags::TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![tags::EXTRASAMPLE_ASSOCALPHA])).unwrap();
            if planar == 1 {
                let mut d = Vec::new();
                d.extend_from_slice(&0.25f32.to_ne_bytes());
                d.extend_from_slice(&0.8f32.to_ne_bytes());
                d.extend_from_slice(&1.0f32.to_ne_bytes());
                d.extend_from_slice(&0.5f32.to_ne_bytes());
                p.write_encoded_strip(0, &d).unwrap();
            } else {
                let mut p0 = Vec::new();
                p0.extend_from_slice(&0u32.to_ne_bytes());
                p0.extend_from_slice(&u32::MAX.to_ne_bytes());
                let mut p1 = Vec::new();
                p1.extend_from_slice(&0x8000_0000u32.to_ne_bytes());
                p1.extend_from_slice(&0xFFFF_FFFFu32.to_ne_bytes());
                p.write_encoded_strip(0, &p0).unwrap();
                p.write_encoded_strip(1, &p1).unwrap();
            }
        });
        let mut gp = open_bytes(g32);
        let mut gi = RgbaImage::begin_with_mode(&mut gp, true, RgbaDecodeMode::Extended).unwrap();
        let mut gr = vec![0u32; 2];
        assert!(gi.get(&mut gp, &mut gr, 2, 1).unwrap());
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
    assert!(!sep_img.get_with_sink(&mut sep_pipe, &mut sr, 4, 2, &mut err_sink2).unwrap());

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
    img.set_col_offset(100);
    assert!(img.get(&mut pipe, &mut sub, 2, 1).unwrap());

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
        src_stride_pixels: 4,
        src_x: 0,
        src_y: 0,
        effective_photometric: tags::PHOTOMETRIC_MINISBLACK,
        effective_bps: 8,
        effective_spp: 1,
        flip: orient_flip(Orientation::TopLeft, Orientation::BotLeft),
        missing_colormap: false,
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
            src_stride_pixels: 4,
            src_x: 0,
            src_y: 0,
            effective_photometric: photo,
            effective_bps: 8,
            effective_spp: if photo == tags::PHOTOMETRIC_SEPARATED { 4 } else { 3 },
            flip: orient_flip(Orientation::TopLeft, Orientation::BotLeft),
            missing_colormap: false,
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
    assert!(crate::validate::tag_value_to_f32_vec(&TagValue::Ascii(b"bad".to_vec())).is_none());

    // Short ColorMap falls back to grayscale warning; short YCbCrSubSampling uses default [2,2]; SGILOG+RGB rejected
    let short_cmap = build_doc(|p| {
        set_base_stripped(p, 2, 1, 8, 1, tags::PHOTOMETRIC_PALETTE, 1, 1);
        p.set_field(tags::TIFFTAG_COLORMAP, TagValue::Short(vec![0; 10])).unwrap();
        p.write_encoded_strip(0, &[1u8, 2]).unwrap();
    });
    assert!(RgbaImage::begin(&mut open_bytes(short_cmap), false).is_ok());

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
        bitdepth_16_to_8: Some(b16_lut),
        cmap16: Some([vec![0; 4], vec![0; 4], vec![0; 4]]),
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
            src_stride_pixels: 4,
            src_x: 0,
            src_y: 0,
            effective_photometric: photo,
            effective_bps: bps,
            effective_spp: spp,
            flip: orient_flip(Orientation::TopLeft, Orientation::BotLeft),
            missing_colormap: false,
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
            src_stride_pixels: 4,
            src_x: 0,
            src_y: 0,
            effective_photometric: photo,
            effective_bps: bps,
            effective_spp: spp,
            flip: orient_flip(Orientation::TopLeft, Orientation::BotLeft),
            missing_colormap: false,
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
        assert!(!read_rgba_image(&mut open_bytes(doc), w, h, &mut out, false).unwrap());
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
                assert!(!res.unwrap());
            }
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
            src_stride_pixels: 4,
            src_x: 0,
            src_y: 0,
            effective_photometric: photo,
            effective_bps: bps,
            effective_spp: spp,
            flip: orient_flip(Orientation::TopLeft, Orientation::BotLeft),
            missing_colormap: false,
        };
        put_separate_default(&cs, &mut rbuf, rect, planes_sep).unwrap();
    }

    let _ = DiagArg::Str(String::new());
}
