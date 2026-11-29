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

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tiff_core::tags::{
    COMPRESSION_LZW, COMPRESSION_NONE, EXIFTAG_EXIFVERSION, EXIFTAG_EXPOSURETIME,
    EXTRASAMPLE_UNASSALPHA, FILLORDER_MSB2LSB, GPSTAG_LATITUDE, GPSTAG_LATITUDEREF,
    ORIENTATION_TOPLEFT, PHOTOMETRIC_RGB, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE, PREDICTOR_FLOATINGPOINT,
    RESUNIT_INCH, SAMPLEFORMAT_IEEEFP, SAMPLEFORMAT_UINT, TIFFPRINT_STRIPS, TIFFTAG_ARTIST,
    TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION, TIFFTAG_DOTRANGE, TIFFTAG_EXIFIFD,
    TIFFTAG_EXTRASAMPLES, TIFFTAG_FILLORDER, TIFFTAG_GPSIFD, TIFFTAG_IMAGEDEPTH,
    TIFFTAG_IMAGEDESCRIPTION, TIFFTAG_IMAGELENGTH, TIFFTAG_IMAGEWIDTH, TIFFTAG_INKSET,
    TIFFTAG_JPEGTABLES, TIFFTAG_JPEGQUALITY, TIFFTAG_LERC_MAXZERROR, TIFFTAG_MAXSAMPLEVALUE,
    TIFFTAG_MINSAMPLEVALUE, TIFFTAG_NUMBEROFINKS, TIFFTAG_ORIENTATION, TIFFTAG_PHOTOMETRIC,
    TIFFTAG_PLANARCONFIG, TIFFTAG_PREDICTOR, TIFFTAG_REFERENCEBLACKWHITE, TIFFTAG_RESOLUTIONUNIT,
    TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLEFORMAT, TIFFTAG_SAMPLESPERPIXEL, TIFFTAG_SOFTWARE,
    TIFFTAG_STRIPBYTECOUNTS, TIFFTAG_STRIPOFFSETS, TIFFTAG_SUBFILETYPE, TIFFTAG_SUBIFD,
    TIFFTAG_THRESHHOLDING, TIFFTAG_TILEBYTECOUNTS, TIFFTAG_TILEDEPTH, TIFFTAG_TILELENGTH,
    TIFFTAG_TILEOFFSETS, TIFFTAG_TILEWIDTH, TIFFTAG_YCBCRCOEFFICIENTS, TIFFTAG_YCBCRPOSITIONING,
    TIFFTAG_YCBCRSUBSAMPLING, TIFFTAG_ZIPQUALITY, YCBCRPOSITION_CENTERED,
};

use super::*;
use crate::codec_hooks::{CodecFactory, CodecFieldVal, CodecHooks, CodecInfo};
use crate::field::{set_tag_extender, FieldInfo, TagExtender};
use crate::stream::{MemoryIo, VecDiagnosticHandler};

use crate::GLOBAL_EXTENDER_TEST_MUTEX;

struct MockHooks {
    scheme: u16,
    quality: i32,
    upsampled: bool,
    cleaned_up: Arc<AtomicBool>,
    extra_vals: BTreeMap<u32, CodecFieldVal>,
}

impl CodecHooks for MockHooks {
    fn scheme(&self) -> u16 {
        self.scheme
    }

    fn name(&self) -> &str {
        "MockCodec"
    }

    fn fixup_tags(&mut self, dir: &mut CodecDirSnapshot) -> TiffResult<()> {
        if dir.compression == COMPRESSION_LZW {
            dir.bits_per_sample = 8;
            dir.samples_per_pixel = 3;
            dir.planar_config = PLANARCONFIG_SEPARATE;
            dir.photometric = PHOTOMETRIC_RGB;
            dir.sample_format = SAMPLEFORMAT_IEEEFP;
            dir.ycbcr_subsampling = [2, 1];
            dir.rows_per_strip = 4;
        }
        Ok(())
    }

    fn vset_field(&mut self, tag: u32, val: CodecFieldVal) -> TiffResult<bool> {
        if tag == TIFFTAG_JPEGQUALITY {
            self.quality = val.as_i32().unwrap_or(75).clamp(1, 100);
            return Ok(true);
        }
        if (65990..=65999).contains(&tag) {
            self.extra_vals.insert(tag, val);
            return Ok(true);
        }
        Ok(false)
    }

    fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        if tag == TIFFTAG_JPEGQUALITY {
            Some(CodecFieldVal::I32(self.quality))
        } else {
            self.extra_vals.get(&tag).cloned()
        }
    }

    fn print_dir(&self, out: &mut dyn fmt::Write, _flags: u32) -> fmt::Result {
        writeln!(out, "  MockCodec Quality: {}", self.quality)
    }

    fn cleanup(&mut self) {
        self.cleaned_up.store(true, Ordering::Relaxed);
    }

    fn is_upsampled(&self) -> bool {
        self.upsampled
    }
}

struct MockFactory {
    cleaned_up: Arc<AtomicBool>,
}

impl CodecFactory for MockFactory {
    fn create_hooks(&self, scheme: u16) -> Option<Box<dyn CodecHooks>> {
        if scheme == COMPRESSION_LZW {
            Some(Box::new(MockHooks {
                scheme,
                quality: 85,
                upsampled: true,
                cleaned_up: Arc::clone(&self.cleaned_up),
                extra_vals: BTreeMap::new(),
            }))
        } else {
            None
        }
    }

    fn find_codec(&self, scheme: u16) -> Option<CodecInfo> {
        if scheme == 9999 {
            Some(CodecInfo {
                name: Cow::Borrowed("InfoOnlyCodec"),
                scheme,
                is_configured: true,
            })
        } else {
            None
        }
    }
}

fn mem_io_with_bytes(data: Vec<u8>) -> Box<dyn TiffIo> {
    Box::new(MemoryIo::from_vec(data, "mem"))
}

#[test]
fn test_tiff_directory_defaults_set_unset_and_snapshots() {
    let reg = FieldRegistry::standard();
    let mut dir = TiffDirectory::default();
    assert_eq!(dir.get_field(TIFFTAG_COMPRESSION).unwrap().as_u16(), Some(COMPRESSION_NONE));
    assert!(dir.get_field(TIFFTAG_BITSPERSAMPLE).is_none());
    assert!(dir.get_field_defaulted(TIFFTAG_PHOTOMETRIC, &reg).is_none());

    assert_eq!(dir.get_field_defaulted(TIFFTAG_SUBFILETYPE, &reg).unwrap().as_u32(), Some(0));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_BITSPERSAMPLE, &reg).unwrap().as_u16(), Some(1));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_COMPRESSION, &reg).unwrap().as_u16(), Some(COMPRESSION_NONE));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_THRESHHOLDING, &reg).unwrap().as_u16(), Some(1));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_FILLORDER, &reg).unwrap().as_u16(), Some(FILLORDER_MSB2LSB));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_ORIENTATION, &reg).unwrap().as_u16(), Some(ORIENTATION_TOPLEFT));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_SAMPLESPERPIXEL, &reg).unwrap().as_u16(), Some(1));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_ROWSPERSTRIP, &reg).unwrap().as_u32(), Some(u32::MAX));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_MINSAMPLEVALUE, &reg).unwrap().as_u16(), Some(0));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_MAXSAMPLEVALUE, &reg).unwrap().as_u16(), Some(1));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_PLANARCONFIG, &reg).unwrap().as_u16(), Some(PLANARCONFIG_CONTIG));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_RESOLUTIONUNIT, &reg).unwrap().as_u16(), Some(RESUNIT_INCH));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_PREDICTOR, &reg).unwrap().as_u16(), Some(PREDICTOR_NONE));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_INKSET, &reg).unwrap().as_u16(), Some(1));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_NUMBEROFINKS, &reg).unwrap().as_u16(), Some(4));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_DOTRANGE, &reg).unwrap().as_u16_slice(), Some(&[0, 1][..]));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_SAMPLEFORMAT, &reg).unwrap().as_u16(), Some(SAMPLEFORMAT_UINT));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_YCBCRSUBSAMPLING, &reg).unwrap().as_u16_slice(), Some(&[2, 2][..]));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_YCBCRPOSITIONING, &reg).unwrap().as_u16(), Some(YCBCRPOSITION_CENTERED));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_IMAGEDEPTH, &reg).unwrap().as_u32(), Some(1));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_TILEDEPTH, &reg).unwrap().as_u32(), Some(1));
    assert!(dir.get_field_defaulted(TIFFTAG_YCBCRCOEFFICIENTS, &reg).is_some());
    assert!(dir.get_field_defaulted(TIFFTAG_REFERENCEBLACKWHITE, &reg).is_some());

    // BitsPerSample=16 & YCbCr ReferenceBlackWhite branch
    dir.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![16]), &reg).unwrap();
    dir.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_YCBCR]), &reg).unwrap();
    assert_eq!(dir.get_field_defaulted(TIFFTAG_MAXSAMPLEVALUE, &reg).unwrap().as_u16(), Some(u16::MAX));
    let rbw = dir.get_field_defaulted(TIFFTAG_REFERENCEBLACKWHITE, &reg).unwrap();
    assert_eq!(rbw.len(), 6);

    // Custom tags list + unset_field across Compression, SubIFD, StripOffsets, StripByteCounts
    dir.set_field(TIFFTAG_ARTIST, TagValue::from_str("Ada"), &reg).unwrap();
    dir.set_field(TIFFTAG_SOFTWARE, TagValue::from_str("Rust"), &reg).unwrap();
    assert_eq!(dir.tag_list_count(), 2);
    assert_eq!(dir.tag_list_entry(0), Some(TIFFTAG_ARTIST));
    assert_eq!(dir.tag_list_entry(1), Some(TIFFTAG_SOFTWARE));
    assert_eq!(dir.tag_list_entry(2), None);
    assert!(dir.unset_field(TIFFTAG_ARTIST));
    assert!(!dir.unset_field(TIFFTAG_ARTIST));
    assert_eq!(dir.tag_list_count(), 1);
    dir.set_field(TIFFTAG_SUBIFD, TagValue::Ifd8(vec![100, 200]), &reg).unwrap();
    assert!(dir.unset_field(TIFFTAG_SUBIFD));
    dir.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![100]), &reg).unwrap();
    assert!(dir.unset_field(TIFFTAG_STRIPOFFSETS));
    dir.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![50]), &reg).unwrap();
    assert!(dir.unset_field(TIFFTAG_STRIPBYTECOUNTS));
    assert!(dir.unset_field(TIFFTAG_COMPRESSION));
    assert_eq!(dir.get_field_defaulted(TIFFTAG_COMPRESSION, &reg).unwrap().as_u16(), Some(COMPRESSION_NONE));

    // Geometry & codec_snapshot (tiled & stripped)
    dir.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]), &reg).unwrap();
    dir.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB]), &reg).unwrap();
    dir.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32]), &reg).unwrap();
    dir.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![32]), &reg).unwrap();
    dir.set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_FLOATINGPOINT]), &reg).unwrap();
    dir.set_field(TIFFTAG_JPEGTABLES, TagValue::Undefined(vec![0xff, 0xd8]), &reg).unwrap();
    dir.set_field(TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![EXTRASAMPLE_UNASSALPHA]), &reg).unwrap();
    let snap_strip = dir.codec_snapshot(true, false);
    assert!(!snap_strip.is_tiled);
    assert!(snap_strip.is_big_endian);
    assert!(!snap_strip.read_mode);
    assert_eq!(snap_strip.predictor, PREDICTOR_FLOATINGPOINT);
    assert_eq!(snap_strip.jpeg_tables, Some(vec![0xff, 0xd8]));
    assert_eq!(snap_strip.extra_samples, vec![EXTRASAMPLE_UNASSALPHA]);
    assert!(snap_strip.strip_size > 0);

    dir.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16]), &reg).unwrap();
    dir.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16]), &reg).unwrap();
    assert!(dir.is_tiled);
    let snap_tile = dir.codec_snapshot(false, true);
    assert!(snap_tile.is_tiled);
    assert!(snap_tile.tile_size > 0);
    assert!(dir.unset_field(TIFFTAG_TILEWIDTH));
    assert!(dir.is_tiled);
    assert!(dir.unset_field(TIFFTAG_TILELENGTH));
    assert!(!dir.is_tiled);

    // Validation errors on set_field and geometry
    assert!(matches!(
        dir.set_field(61234, TagValue::Short(vec![1]), &reg),
        Err(TiffError::UnknownTag { .. })
    ));
    assert!(matches!(
        dir.set_field(TIFFTAG_IMAGEWIDTH, TagValue::from_str("bad"), &reg),
        Err(TiffError::InvalidTagValue { .. })
    ));
    assert!(matches!(
        dir.set_field(TIFFTAG_SUBIFD, TagValue::Float(vec![1.0]), &reg),
        Err(TiffError::InvalidTagValue { .. })
    ));
    assert!(matches!(
        dir.set_field(TIFFTAG_SUBIFD, TagValue::Ifd8(vec![0; 65536]), &reg),
        Err(TiffError::InvalidTagValue { .. })
    ));
    assert!(matches!(
        dir.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Float(vec![1.0]), &reg),
        Err(TiffError::InvalidTagValue { .. })
    ));
    assert!(matches!(
        dir.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Float(vec![1.0]), &reg),
        Err(TiffError::InvalidTagValue { .. })
    ));
    dir.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2]), &reg).unwrap();
    assert!(dir.geometry().is_err());
    dir.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::from_str("x"), &reg).ok();
    dir.tags.insert(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Ascii(b"xx\0".to_vec()));
    assert!(dir.geometry().is_err());
}

struct RestoreExtender(Option<TagExtender>);
impl Drop for RestoreExtender {
    fn drop(&mut self) {
        set_tag_extender(self.0.take());
    }
}

#[test]
fn test_document_open_modes_extender_and_codec_hooks() {
    let _guard = GLOBAL_EXTENDER_TEST_MUTEX.lock().unwrap_or_else(|p| p.into_inner());
    let prev_ext = set_tag_extender(Some(Arc::new(move |reg| {
        let _ = reg.merge_field_info(&[FieldInfo {
            tag: 65123,
            read_count: 1,
            write_count: 1,
            field_type: TiffDataType::Long,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "CustomExtenderTag".into(),
        }]);
    })));
    let _restore = RestoreExtender(prev_ext);

    // Invalid mode string
    assert!(TiffDocument::open(mem_io_with_bytes(Vec::new()), "z").is_err());

    // Header-only write ('wh') must NOT invoke TagExtender
    let mut doc_wh = TiffDocument::open(mem_io_with_bytes(Vec::new()), "wh").unwrap();
    assert_eq!(doc_wh.current_directory(), TIFF_NON_EXISTENT_DIR_NUMBER);
    assert!(doc_wh.field_with_tag(65123).is_none());
    doc_wh.flush().unwrap();

    // Open 'w8bL' (BigTIFF Big-Endian LSB2MSB) WITH TagExtender + MockFactory
    let cleaned = Arc::new(AtomicBool::new(false));
    let factory: Arc<dyn CodecFactory> = Arc::new(MockFactory {
        cleaned_up: Arc::clone(&cleaned),
    });
    let mut doc = TiffDocument::open_with_options(
        mem_io_with_bytes(Vec::new()),
        "w8bL",
        OpenOptions::default(),
        Arc::new(VecDiagnosticHandler::new()),
        Some(Arc::clone(&factory)),
    )
    .unwrap();
    assert!(doc.is_big_tiff());
    assert!(doc.is_big_endian());
    assert!(!doc.is_msb2lsb());
    assert!(!doc.is_upsampled());
    let _ = format!("{doc:?}");
    assert!(doc.field_with_name("CustomExtenderTag").is_some());
    assert!(doc.find_field(65123, TiffDataType::Long).is_some());
    doc.merge_field_info(&[FieldInfo {
        tag: 65124,
        read_count: 1,
        write_count: 1,
        field_type: TiffDataType::Short,
        field_bit: FIELD_CUSTOM,
        ok_to_change: true,
        pass_count: false,
        name: "MergedTag".into(),
    }])
    .unwrap();

    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
    doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW])).unwrap();
    assert!(doc.is_upsampled());

    // Pseudo tags & codec-only tags via set_field/get_field/get_field_defaulted across all CodecFieldVal variants
    doc.set_field(TIFFTAG_JPEGQUALITY, TagValue::SLong(vec![150])).unwrap();
    assert_eq!(doc.get_field(TIFFTAG_JPEGQUALITY).unwrap().as_i32(), Some(100));
    assert_eq!(doc.get_field_defaulted(TIFFTAG_JPEGQUALITY).unwrap().as_i32(), Some(100));
    assert_eq!(doc.get_field_defaulted(TIFFTAG_ORIENTATION).unwrap().as_u16(), Some(ORIENTATION_TOPLEFT));
    doc.set_field(65999, TagValue::Short(vec![42])).unwrap();
    assert_eq!(doc.get_field(65999).unwrap().as_u16(), Some(42));
    doc.set_field(65998, TagValue::Short(vec![1, 2])).unwrap();
    assert_eq!(doc.get_field(65998).unwrap().as_u16_slice(), Some(&[1, 2][..]));
    doc.set_field(65997, TagValue::Long(vec![77])).unwrap();
    assert_eq!(doc.get_field(65997).unwrap().as_u32(), Some(77));
    doc.set_field(65996, TagValue::SLong(vec![-5])).unwrap();
    assert_eq!(doc.get_field(65996).unwrap().as_i32(), Some(-5));
    doc.set_field(65995, TagValue::Long8(vec![999_999_999_999])).unwrap();
    assert_eq!(doc.get_field(65995).unwrap().as_u64(), Some(999_999_999_999));
    doc.set_field(65994, TagValue::Double(vec![3.5])).unwrap();
    assert_eq!(doc.get_field(65994).unwrap().as_f64(), Some(3.5));
    doc.set_field(65993, TagValue::Float(vec![1.5])).unwrap();
    assert_eq!(doc.get_field(65993).unwrap().as_f64(), Some(1.5));
    doc.set_field(65992, TagValue::Undefined(vec![1, 2, 3])).unwrap();
    assert_eq!(doc.get_field(65992).unwrap().as_bytes(), Some(&[1, 2, 3][..]));
    // Hint mismatch fallbacks (Int hint with Float, Uint16 hint with Long, Uint32 hint with Ascii, Double hint with Ascii)
    doc.set_field(TIFFTAG_LERC_MAXZERROR, TagValue::Double(vec![0.25])).unwrap();
    doc.set_field(TIFFTAG_LERC_MAXZERROR, TagValue::Ascii(b"x\0".to_vec())).unwrap();
    doc.set_field(TIFFTAG_ZIPQUALITY, TagValue::Short(vec![6])).unwrap();
    doc.set_field(TIFFTAG_ZIPQUALITY, TagValue::Float(vec![6.0])).unwrap();
    doc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![8])).unwrap();
    assert!(!doc.is_tiled());
    doc.set_field(65123, TagValue::Long(vec![123456])).unwrap();
    doc.set_field(65124, TagValue::Short(vec![7])).unwrap();
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long8(vec![512, 600])).unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long8(vec![64, 64])).unwrap();

    // Direct unknown tag in current_dir.tags + print_directory
    doc.current_dir.tags.insert(65200, TagValue::Short(vec![9]));
    let mut printed = String::new();
    doc.print_directory(&mut printed, TIFFPRINT_STRIPS as u32).unwrap();
    assert!(printed.contains("TIFF Directory at offset"));
    assert!(printed.contains("CustomExtenderTag: 123456"));
    assert!(printed.contains("Tag 65200: 9"));
    assert!(printed.contains("MockCodec Quality: 100"));

    assert!(doc.unset_field(TIFFTAG_COMPRESSION));
    assert!(cleaned.load(Ordering::Relaxed));
    assert!(!doc.is_upsampled());
    doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW])).unwrap();
    doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![9999])).unwrap();
    assert_eq!(doc.codec_hooks.name(), "InfoOnlyCodec");
    doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![32946])).unwrap();
    assert_eq!(doc.codec_hooks.name(), "Compression 32946");
    doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW])).unwrap();
    assert!(doc.set_field(TIFFTAG_COMPRESSION, TagValue::Ascii(b"x\0".to_vec())).is_err());
    assert!(doc.set_field(65888, TagValue::Short(vec![1])).is_err());

    doc.write_directory().unwrap();

    // Reopen with MockFactory -> fixup_tags applies on read!
    let written_bytes = {
        let mut out = Vec::new();
        let sz = doc.io_size().unwrap() as usize;
        out.resize(sz, 0);
        doc.read_raw_at(0, &mut out).unwrap();
        out
    };
    drop(_restore);

    let doc_r = TiffDocument::open_with_options(
        mem_io_with_bytes(written_bytes),
        "r",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        Some(factory),
    )
    .unwrap();
    assert_eq!(doc_r.get_field(TIFFTAG_BITSPERSAMPLE).unwrap().as_u16(), Some(8));
    assert_eq!(doc_r.get_field(TIFFTAG_SAMPLESPERPIXEL).unwrap().as_u16(), Some(3));
    assert_eq!(doc_r.get_field(TIFFTAG_PLANARCONFIG).unwrap().as_u16(), Some(PLANARCONFIG_SEPARATE));
    assert_eq!(doc_r.get_field(TIFFTAG_PHOTOMETRIC).unwrap().as_u16(), Some(PHOTOMETRIC_RGB));
    assert_eq!(doc_r.get_field(TIFFTAG_SAMPLEFORMAT).unwrap().as_u16(), Some(SAMPLEFORMAT_IEEEFP));
    assert_eq!(doc_r.get_field(TIFFTAG_YCBCRSUBSAMPLING).unwrap().as_u16_slice(), Some(&[2, 1][..]));
    assert_eq!(doc_r.get_field(TIFFTAG_ROWSPERSTRIP).unwrap().as_u32(), Some(4));
    assert_eq!(doc_r.is_byte_swapped(), doc_r.header.endian.is_byte_swapped());
    assert_eq!(doc_r.tag_list_count(), doc_r.current_dir.tag_list_count());
    assert_eq!(doc_r.tag_list_entry(0), doc_r.current_dir.tag_list_entry(0));
    let _ = doc_r.geometry().unwrap();
    let _ = doc_r.codec_snapshot();

    // Empty header-only file fails 'r'/'r+' unless 'h' is set
    let mut empty_hdr_io = MemoryIo::new("empty_hdr");
    TiffHeader::classic(Endian::Little, 0).write_to(&mut empty_hdr_io).unwrap();
    let empty_bytes = empty_hdr_io.into_vec();
    assert!(TiffDocument::open(mem_io_with_bytes(empty_bytes.clone()), "r").is_err());
    assert!(TiffDocument::open(mem_io_with_bytes(empty_bytes.clone()), "r+").is_err());
    let mut doc_rh = TiffDocument::open(mem_io_with_bytes(empty_bytes), "rh").unwrap();
    assert!(!doc_rh.read_directory().unwrap());
}

#[test]
fn test_strip_chopping_navigation_loops_and_append() {
    // Write a single-strip 32x1000 uncompressed image -> should chop in "r", not in "rc".
    let mut doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "wl").unwrap();
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![1000])).unwrap();
    doc.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    doc.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
    let pixels = vec![0x55_u8; 32 * 1000];
    let pix_off = doc.append_data(&pixels).unwrap();
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![pix_off as u32])).unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![pixels.len() as u32])).unwrap();
    doc.write_directory().unwrap();

    // Directory 1 (for multi-dir navigation & append tests)
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    let p2_off = doc.append_data(&[1; 16]).unwrap();
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![p2_off as u32])).unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![16])).unwrap();
    doc.write_directory().unwrap();

    let sz = doc.io_size().unwrap() as usize;
    let mut file_bytes = vec![0_u8; sz];
    doc.read_raw_at(0, &mut file_bytes).unwrap();

    // Open in 'r' -> automatic strip chopping on dir 0!
    let mut doc_chop = TiffDocument::open(mem_io_with_bytes(file_bytes.clone()), "r").unwrap();
    assert!(doc_chop.current_dir.is_strip_chopped);
    assert_eq!(doc_chop.get_field(TIFFTAG_ROWSPERSTRIP).unwrap().as_u32(), Some(256));
    assert!(!doc_chop.last_directory());
    assert_eq!(doc_chop.number_of_directories().unwrap(), 2);
    assert!(doc_chop.read_directory().unwrap());
    assert_eq!(doc_chop.current_directory(), 1);
    assert!(doc_chop.last_directory());
    assert!(!doc_chop.read_directory().unwrap());
    assert!(doc_chop.set_directory(0).unwrap());
    assert!(!doc_chop.set_directory(10).unwrap());

    // Max dir count cap enforcement
    doc_chop.set_max_dir_count(1);
    assert_eq!(doc_chop.max_dir_count(), 1);
    let mut doc_cap = TiffDocument::open(mem_io_with_bytes(file_bytes.clone()), "r").unwrap();
    doc_cap.set_max_dir_count(1);
    assert!(doc_cap.number_of_directories().is_err());

    // Open in 'rc' -> strip chopping disabled!
    let mut doc_nochop = TiffDocument::open(mem_io_with_bytes(file_bytes.clone()), "rc").unwrap();
    assert!(!doc_nochop.current_dir.is_strip_chopped);
    assert_eq!(doc_nochop.get_strile_offset_with_err(0).unwrap(), pix_off);

    // Append mode ('a') on existing file adds dir 2, and 'a' on empty creates new file
    let mut doc_append = TiffDocument::open(mem_io_with_bytes(file_bytes.clone()), "a").unwrap();
    assert_eq!(doc_append.current_directory(), TIFF_NON_EXISTENT_DIR_NUMBER);
    doc_append.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![2])).unwrap();
    doc_append.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2])).unwrap();
    doc_append.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![8])).unwrap();
    doc_append.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![4])).unwrap();
    doc_append.write_directory().unwrap();
    assert_eq!(doc_append.current_directory(), 2);
    assert_eq!(doc_append.number_of_directories().unwrap(), 3);

    let mut doc_append_new = TiffDocument::open(mem_io_with_bytes(Vec::new()), "a").unwrap();
    doc_append_new.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![2])).unwrap();
    doc_append_new.write_directory().unwrap();
    assert_eq!(doc_append_new.number_of_directories().unwrap(), 1);

    // IFD loop in file: point dir 1's next_ifd_offset back to dir 0!
    let mut doc_probe = TiffDocument::open(mem_io_with_bytes(file_bytes.clone()), "r").unwrap();
    doc_probe.set_directory(1).unwrap();
    let off0 = doc_probe.dir_offsets[0];
    let off1 = doc_probe.dir_offsets[1];
    let (_, _, ptr1, _) = ifd::peek_ifd_header(&mut *doc_probe.io, &doc_probe.header, off1).unwrap();
    let mut looped_bytes = file_bytes;
    looped_bytes[ptr1 as usize..ptr1 as usize + 4].copy_from_slice(&(off0 as u32).to_le_bytes());

    let diag = Arc::new(VecDiagnosticHandler::new());
    let mut doc_loop = TiffDocument::open_with_options(
        mem_io_with_bytes(looped_bytes),
        "r",
        OpenOptions::default(),
        Arc::clone(&diag) as Arc<dyn DiagnosticHandler>,
        None,
    )
    .unwrap();
    // number_of_directories warns on loop and stops safely at 2!
    assert_eq!(doc_loop.number_of_directories().unwrap(), 2);
    assert!(diag.warnings().len() >= 2);
    assert!(doc_loop.read_directory().unwrap());
    assert!(matches!(doc_loop.read_directory(), Err(TiffError::IfdLoop { .. })));
}

#[test]
fn test_subifd_and_exif_gps_custom_directories() {
    // Test Classic AND BigTIFF SubIFD + EXIF + GPS + custom directory workflows
    for mode in ["wl", "w8l"] {
        let mut doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), mode).unwrap();

        // Create EXIF directory
        doc.create_exif_directory().unwrap();
        doc.set_field(EXIFTAG_EXPOSURETIME, TagValue::Rational(vec![(1, 125)])).unwrap();
        doc.set_field(EXIFTAG_EXIFVERSION, TagValue::Undefined(b"0232".to_vec())).unwrap();
        assert!(doc.write_directory().is_err()); // must use write_custom_directory
        assert!(doc.checkpoint_directory().is_err());
        let exif_off = doc.write_custom_directory().unwrap();

        // Create GPS directory
        doc.create_gps_directory().unwrap();
        doc.set_field(GPSTAG_LATITUDEREF, TagValue::from_str("N")).unwrap();
        doc.set_field(GPSTAG_LATITUDE, TagValue::Rational(vec![(37, 1), (46, 1), (0, 1)])).unwrap();
        let gps_off = doc.write_custom_directory().unwrap();

        // Create user custom directory
        let mut custom_reg = FieldRegistry::empty();
        custom_reg
            .merge_field_info(&[FieldInfo {
                tag: 500,
                read_count: 1,
                write_count: 1,
                field_type: TiffDataType::Long,
                field_bit: FIELD_CUSTOM,
                ok_to_change: true,
                pass_count: false,
                name: "PrivateCustomTag".into(),
            }])
            .unwrap();
        doc.create_custom_directory(&custom_reg).unwrap();
        doc.set_field(500, TagValue::Long(vec![9876])).unwrap();
        let custom_off = doc.write_custom_directory().unwrap();

        // Back to main directory 0 with 2 SubIFDs + EXIF + GPS links
        doc.create_directory().unwrap();
        assert!(doc.write_custom_directory().is_err());
        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![64])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![64])).unwrap();
        doc.set_field(TIFFTAG_SUBIFD, TagValue::Ifd8(vec![0, 0])).unwrap();
        doc.set_field(TIFFTAG_EXIFIFD, TagValue::Long8(vec![exif_off])).unwrap();
        doc.set_field(TIFFTAG_GPSIFD, TagValue::Long8(vec![gps_off])).unwrap();
        doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![8])).unwrap();
        doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![64])).unwrap();
        doc.write_directory().unwrap();

        // Next 2 write_directory calls write SubIFD children!
        // Attempting to nest SubIFDs inside a SubIFD must fail!
        assert!(matches!(
            doc.set_field(TIFFTAG_SUBIFD, TagValue::Ifd8(vec![0])),
            Err(TiffError::Unsupported(_))
        ));
        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![32])).unwrap();
        doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![8])).unwrap();
        doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![32])).unwrap();
        doc.write_directory().unwrap();

        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
        doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![8])).unwrap();
        doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![16])).unwrap();
        doc.write_directory().unwrap();

        // Next write_directory resumes main chain (directory 1)!
        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![128])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![128])).unwrap();
        doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![8])).unwrap();
        doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![128])).unwrap();
        doc.write_directory().unwrap();

        let sz = doc.io_size().unwrap() as usize;
        let mut bytes = vec![0_u8; sz];
        doc.read_raw_at(0, &mut bytes).unwrap();

        let mut reader = TiffDocument::open(mem_io_with_bytes(bytes), "r").unwrap();
        assert_eq!(reader.number_of_directories().unwrap(), 2);
        let sub_offs = reader.get_field(TIFFTAG_SUBIFD).unwrap().as_u32_slice().map(|s| {
            s.iter().map(|&x| u64::from(x)).collect::<Vec<_>>()
        }).or_else(|| {
            reader.get_field(TIFFTAG_SUBIFD).unwrap().as_u64_slice().map(|s| s.to_vec())
        }).unwrap();
        assert_eq!(sub_offs.len(), 2);
        assert!(sub_offs[0] > 0 && sub_offs[1] > sub_offs[0]);

        let ex_off = reader.get_field(TIFFTAG_EXIFIFD).unwrap().as_u64().unwrap();
        let gp_off = reader.get_field(TIFFTAG_GPSIFD).unwrap().as_u64().unwrap();

        reader.set_sub_directory(sub_offs[0]).unwrap();
        assert_eq!(reader.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(32));
        reader.set_sub_directory(sub_offs[1]).unwrap();
        assert_eq!(reader.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(16));

        reader.set_directory(1).unwrap();
        assert_eq!(reader.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(128));

        reader.read_exif_directory(ex_off).unwrap();
        assert_eq!(reader.get_field(EXIFTAG_EXPOSURETIME).unwrap().as_f64(), Some(1.0 / 125.0));
        let mut exif_out = String::new();
        reader.print_directory(&mut exif_out, 0).unwrap();
        assert!(exif_out.contains("ExposureTime:"));

        reader.read_gps_directory(gp_off).unwrap();
        assert_eq!(reader.get_field(GPSTAG_LATITUDEREF).unwrap().as_str(), Some("N"));

        reader.read_custom_directory(custom_off, &custom_reg).unwrap();
        assert_eq!(reader.get_field(500).unwrap().as_u32(), Some(9876));
        assert!(reader.read_custom_directory(0, &custom_reg).is_err());
    }
}

#[test]
fn test_checkpoint_rewrite_rewrite_field_unlink_and_readonly_guards() {
    let mut doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "wl").unwrap();
    // Reserve a ghost header gap at offset 64
    doc.set_write_offset(64);
    assert!(doc.rewrite_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![1])).is_err());

    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![10])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![10])).unwrap();
    doc.set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("v1")).unwrap();
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![200])).unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![100])).unwrap();
    doc.checkpoint_directory().unwrap();
    let cp_off = doc.current_dir_offset();
    assert_eq!(cp_off, 64);

    // Update and checkpoint again, then finish with write_directory
    doc.set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("v2_longer_description")).unwrap();
    doc.checkpoint_directory().unwrap();
    assert_ne!(doc.current_dir_offset(), cp_off);
    doc.set_field(TIFFTAG_ARTIST, TagValue::from_str("Bob")).unwrap();
    doc.write_directory().unwrap();

    // Dir 1 via rewrite_directory on unwritten dir -> delegates to write_directory
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![20])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![20])).unwrap();
    doc.set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("dir1")).unwrap();
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![300])).unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![200])).unwrap();
    doc.rewrite_directory().unwrap();

    // Dir 2 via flush()
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![30])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![30])).unwrap();
    doc.set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("dir2")).unwrap();
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![400])).unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![300])).unwrap();
    doc.flush().unwrap();
    doc.flush().unwrap(); // second flush is a clean no-op for directories

    // Switch to dir 0, rewrite_field inline & out-of-line, then rewrite_directory
    assert!(doc.set_directory(0).unwrap());
    doc.rewrite_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![11])).unwrap();
    doc.rewrite_field(
        TIFFTAG_IMAGEDESCRIPTION,
        TagValue::from_str("in_place_replaced_longer_string"),
    )
    .unwrap();
    assert!(doc.rewrite_field(TIFFTAG_JPEGQUALITY, TagValue::SLong(vec![80])).is_err());
    assert!(doc.rewrite_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).is_err());

    doc.set_field(TIFFTAG_SOFTWARE, TagValue::from_str("rewritten_dir0")).unwrap();
    doc.rewrite_directory().unwrap();
    assert_eq!(doc.number_of_directories().unwrap(), 3);
    assert!(doc.set_directory(0).unwrap());
    assert_eq!(doc.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(11));
    assert_eq!(
        doc.get_field(TIFFTAG_IMAGEDESCRIPTION).unwrap().as_str(),
        Some("in_place_replaced_longer_string")
    );
    assert_eq!(doc.get_field(TIFFTAG_SOFTWARE).unwrap().as_str(), Some("rewritten_dir0"));
    assert!(doc.set_directory(1).unwrap());
    assert_eq!(doc.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(20));

    // Unlink validation & chain patching (0, out-of-range, middle 2, first 1, remaining 1)
    assert!(doc.unlink_directory(0).is_err());
    assert!(doc.unlink_directory(99).is_err());
    doc.unlink_directory(2).unwrap();
    assert_eq!(doc.current_directory(), TIFF_NON_EXISTENT_DIR_NUMBER);
    assert_eq!(doc.number_of_directories().unwrap(), 2);
    assert!(doc.set_directory(1).unwrap());
    assert_eq!(doc.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(30));

    doc.unlink_directory(1).unwrap();
    assert_eq!(doc.number_of_directories().unwrap(), 1);
    assert!(doc.set_directory(0).unwrap());
    assert_eq!(doc.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(30));

    doc.unlink_directory(1).unwrap();
    assert_eq!(doc.number_of_directories().unwrap(), 0);

    // Read-only stream rejects all mutating operations cleanly
    let mut ro_io = MemoryIo::new("ro");
    TiffHeader::classic(Endian::Little, 8).write_to(&mut ro_io).unwrap();
    let mut tags = BTreeMap::new();
    tags.insert(TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![8]));
    tags.insert(TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![8]));
    ifd::write_ifd(&mut ro_io, &TiffHeader::classic(Endian::Little, 8), 8, &tags, 0, false, &mut AllocTracker::default()).unwrap();
    let mut ro_doc = TiffDocument::open(mem_io_with_bytes(ro_io.into_vec()), "r").unwrap();
    assert!(ro_doc.write_directory().is_err());
    assert!(ro_doc.checkpoint_directory().is_err());
    assert!(ro_doc.rewrite_directory().is_err());
    assert!(ro_doc.rewrite_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![9])).is_err());
    assert!(ro_doc.unlink_directory(1).is_err());
    assert!(ro_doc.defer_strile_array_writing().is_err());
    assert!(ro_doc.force_strile_array_writing().is_err());
    assert!(ro_doc.write_raw_at(0, &[1, 2]).is_err());
    assert!(ro_doc.append_data(&[1, 2]).is_err());
    assert!(ro_doc.write_custom_directory().is_err());
    ro_doc.flush().unwrap();

    // Classic 4 GiB limit on write_raw_at
    let mut cl_doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "wl").unwrap();
    assert!(matches!(
        cl_doc.write_raw_at(u64::from(u32::MAX), &[1, 2]),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));
}

#[test]
fn test_deferred_cog_workflow_and_lazy_strile_modes_d_and_o() {
    let mut doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    assert!(doc.force_strile_array_writing().is_err()); // not yet written

    doc.defer_strile_array_writing().unwrap();

    // Dir 0: tiled image with 2 tiles
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
    doc.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
    doc.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
    doc.write_directory().unwrap();

    // Dir 1: stripped image with 3 strips
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![12])).unwrap();
    doc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![4])).unwrap();
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![0, 0, 0])).unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![0, 0, 0])).unwrap();
    doc.write_directory().unwrap();
    assert_eq!(doc.deferred_strile_patches.len(), 4);

    // Append tile and strip payloads after IFDs (COG layout)
    let t0 = doc.append_data(&[0x11; 256]).unwrap();
    let t1 = doc.append_data(&[0x22; 256]).unwrap();
    let s0 = doc.append_data(&[0x33; 64]).unwrap();
    let s1 = doc.append_data(&[0x44; 64]).unwrap();
    let s2 = doc.append_data(&[0x55; 70]).unwrap();

    // Non-strile change triggers error on force_strile_array_writing
    doc.set_directory(0).unwrap();
    doc.set_field(TIFFTAG_ARTIST, TagValue::from_str("fail_force")).unwrap();
    assert!(doc.force_strile_array_writing().is_err());

    // Reload dir 0 cleanly, set tile offsets/bytecounts, and force strile array writing!
    doc.set_directory(0).unwrap();
    doc.set_field(TIFFTAG_TILEOFFSETS, TagValue::Long(vec![t0 as u32, t1 as u32])).unwrap();
    doc.set_field(TIFFTAG_TILEBYTECOUNTS, TagValue::Long(vec![256, 256])).unwrap();
    doc.force_strile_array_writing().unwrap();

    // Reload dir 1 cleanly, set strip offsets/bytecounts, and force strile array writing!
    doc.set_directory(1).unwrap();
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![s0 as u32, s1 as u32, s2 as u32])).unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![64, 64, 70])).unwrap();
    doc.force_strile_array_writing().unwrap();
    assert!(doc.deferred_strile_patches.is_empty());
    // Calling force_strile_array_writing again without pending patches fails cleanly
    assert!(doc.force_strile_array_writing().is_err());

    let sz = doc.io_size().unwrap() as usize;
    let mut cog_bytes = vec![0_u8; sz];
    doc.read_raw_at(0, &mut cog_bytes).unwrap();

    // Reopen in 'rD' (defer strile loading until accessed)
    let mut doc_d = TiffDocument::open(mem_io_with_bytes(cog_bytes.clone()), "rD").unwrap();
    assert!(doc_d.current_dir.strip_offsets.is_none());
    assert_eq!(doc_d.get_strile_offset(1), t1);
    assert_eq!(doc_d.get_strile_byte_count(0), 256);
    assert!(doc_d.current_dir.strip_offsets.is_some());
    assert!(doc_d.current_dir.strip_byte_counts.is_some());

    doc_d.set_directory(1).unwrap();
    assert!(doc_d.current_dir.strip_offsets.is_none());
    assert_eq!(doc_d.get_strile_offset_with_err(2).unwrap(), s2);
    assert_eq!(doc_d.get_strile_byte_count_with_err(2).unwrap(), 70);
    let mut strip_buf = vec![0_u8; 70];
    doc_d.read_raw_at(s2, &mut strip_buf).unwrap();
    assert!(strip_buf.iter().all(|&b| b == 0x55));

    // Reopen in 'rO' (O(1) single-element lookup without full-array caching)
    let mut doc_o = TiffDocument::open(mem_io_with_bytes(cog_bytes), "rO").unwrap();
    assert_eq!(doc_o.get_strile_offset_with_err(0).unwrap(), t0);
    assert_eq!(doc_o.get_strile_byte_count_with_err(1).unwrap(), 256);
    assert!(doc_o.current_dir.strip_offsets.is_none());
    assert!(doc_o.current_dir.strip_byte_counts.is_none());
    assert_eq!(doc_o.get_strile_offset(99), 0);
    assert_eq!(doc_o.get_strile_byte_count(99), 0);
}

struct FailWriteAfter {
    inner: MemoryIo,
    fail_after_calls: usize,
    calls: usize,
}

impl TiffIo for FailWriteAfter {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        self.inner.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
        self.calls += 1;
        if self.calls > self.fail_after_calls {
            return Err(TiffError::Io {
                kind: io::ErrorKind::WriteZero,
                message: "injected write failure".into(),
            });
        }
        self.inner.write_at(offset, buf)
    }

    fn size(&mut self) -> TiffResult<u64> {
        self.inner.size()
    }

    fn flush(&mut self) -> TiffResult<()> {
        self.inner.flush()
    }
}

#[test]
fn test_bigtiff_chop_rewrite_field_custom_checkpoint_force_and_write_errors() {
    // 1. BigTIFF strip chopping + BigTIFF rewrite_field (out-of-line & odd-length padding)
    let mut big = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w8l").unwrap();
    big.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
    big.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![1000])).unwrap();
    big.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    big.set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("short")).unwrap();
    let pix = vec![0x77_u8; 32 * 1000];
    let pix_off = big.append_data(&pix).unwrap();
    big.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long8(vec![pix_off])).unwrap();
    big.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long8(vec![pix.len() as u64])).unwrap();
    // Reset write_offset to 0 -> effective_write_offset falls back to io.size()
    big.set_write_offset(0);
    big.write_directory().unwrap();

    // Reopen BigTIFF in r+ -> strip chopping on BigTIFF + clean write_directory() no-op
    let sz = big.io_size().unwrap() as usize;
    let mut bytes = vec![0_u8; sz];
    big.read_raw_at(0, &mut bytes).unwrap();
    let mut big_rw = TiffDocument::open(mem_io_with_bytes(bytes), "r+").unwrap();
    assert!(big_rw.current_dir.is_strip_chopped);
    // Out-of-line odd-length (11 bytes) rewrite_field in BigTIFF
    big_rw
        .rewrite_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("0123456789"))
        .unwrap();
    assert_eq!(
        big_rw.get_field(TIFFTAG_IMAGEDESCRIPTION).unwrap().as_str(),
        Some("0123456789")
    );
    // Clean write_directory skips rewriting disk and resets to blank dir
    big_rw.set_directory(0).unwrap();
    big_rw.write_directory().unwrap();
    assert_eq!(big_rw.current_dir_offset(), 0);

    // 2. rewrite_field inside custom EXIF directory + checkpoint + force_strile_array_writing fallback
    let mut doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    doc.create_exif_directory().unwrap();
    doc.set_field(EXIFTAG_EXPOSURETIME, TagValue::Rational(vec![(1, 60)])).unwrap();
    let ex_off = doc.write_custom_directory().unwrap();
    doc.read_exif_directory(ex_off).unwrap();
    doc.rewrite_field(EXIFTAG_EXPOSURETIME, TagValue::Rational(vec![(1, 250)])).unwrap();
    assert_eq!(
        doc.get_field(EXIFTAG_EXPOSURETIME).unwrap().as_f64(),
        Some(1.0 / 250.0)
    );

    // Checkpoint with defer_strile_array_writing -> force_strile_array_writing BEFORE setting striles uses fallback zeros!
    doc.create_directory().unwrap();
    doc.defer_strile_array_writing().unwrap();
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![0, 0])).unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![0, 0])).unwrap();
    doc.checkpoint_directory().unwrap();
    // Force without manually setting strip_offsets/strip_byte_counts after checkpoint?
    // Clear cached arrays to test fallback vec![0; patch.count] branch!
    doc.current_dir.strip_offsets = None;
    doc.current_dir.strip_byte_counts = None;
    doc.force_strile_array_writing().unwrap();

    // 3. SubIFD write error recovery (failure on child write_ifd and failure on slot patch)
    for fail_after in [3_usize, 4_usize] {
        let fio = FailWriteAfter {
            inner: MemoryIo::new("fail_subifd"),
            fail_after_calls: fail_after,
            calls: 0,
        };
        let mut fdoc = TiffDocument::open(Box::new(fio), "w").unwrap();
        fdoc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
        fdoc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
        fdoc.set_field(TIFFTAG_SUBIFD, TagValue::Ifd8(vec![0])).unwrap();
        fdoc.write_directory().unwrap();
        fdoc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
        fdoc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
        let res = fdoc.write_directory();
        assert!(res.is_err());
        assert!(fdoc.subifd_parent_patch.is_some());
    }
}

struct DirFaultIo {
    inner: MemoryIo,
    reads: usize,
    writes: usize,
    sizes: usize,
    fail_read_on: Option<usize>,
    fail_write_on: Option<usize>,
    fail_size_on: Option<usize>,
}

impl DirFaultIo {
    fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            inner: MemoryIo::from_vec(bytes.to_vec(), "dir_fault"),
            reads: 0,
            writes: 0,
            sizes: 0,
            fail_read_on: None,
            fail_write_on: None,
            fail_size_on: None,
        }
    }
}

impl crate::stream::TiffIo for DirFaultIo {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        let i = self.reads;
        self.reads += 1;
        if self.fail_read_on == Some(i) {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: "dir injected read fault".into(),
            });
        }
        self.inner.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
        let i = self.writes;
        self.writes += 1;
        if self.fail_write_on == Some(i) {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: "dir injected write fault".into(),
            });
        }
        self.inner.write_at(offset, buf)
    }

    fn size(&mut self) -> TiffResult<u64> {
        let i = self.sizes;
        self.sizes += 1;
        if self.fail_size_on == Some(i) {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: "dir injected size fault".into(),
            });
        }
        self.inner.size()
    }

    fn flush(&mut self) -> TiffResult<()> {
        self.inner.flush()
    }
}

struct FailingHooks {
    fail_vset: bool,
    fail_post_encode: bool,
}

impl CodecHooks for FailingHooks {
    fn scheme(&self) -> u16 {
        COMPRESSION_LZW
    }

    fn name(&self) -> &'static str {
        "failing-lzw"
    }

    fn vset_field(&mut self, tag: u32, _val: CodecFieldVal) -> TiffResult<bool> {
        if self.fail_vset && tag == TIFFTAG_JPEGQUALITY {
            return Err(TiffError::Codec {
                scheme: COMPRESSION_LZW,
                message: "injected vset_field error".into(),
            });
        }
        Ok(true)
    }

    fn post_encode(&mut self) -> TiffResult<()> {
        if self.fail_post_encode {
            return Err(TiffError::Codec {
                scheme: COMPRESSION_LZW,
                message: "injected post_encode error".into(),
            });
        }
        Ok(())
    }
}

struct FailingFactory {
    fail_vset: bool,
    fail_post_encode: bool,
}

impl CodecFactory for FailingFactory {
    fn create_hooks(&self, scheme: u16) -> Option<Box<dyn CodecHooks>> {
        if scheme == COMPRESSION_LZW {
            Some(Box::new(FailingHooks {
                fail_vset: self.fail_vset,
                fail_post_encode: self.fail_post_encode,
            }))
        } else {
            None
        }
    }

    fn find_codec(&self, _scheme: u16) -> Option<CodecInfo> {
        None
    }
}

struct FailFmtWriter {
    fail_on: usize,
    writes: usize,
    buf: String,
}

impl std::fmt::Write for FailFmtWriter {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let idx = self.writes;
        self.writes += 1;
        if idx == self.fail_on {
            return Err(std::fmt::Error);
        }
        self.buf.push_str(s);
        Ok(())
    }
}

fn shared_fault_io_ok() -> (
    std::sync::Arc<std::sync::Mutex<SharedFaultState>>,
    Box<dyn crate::stream::TiffIo>,
) {
    let state = std::sync::Arc::new(std::sync::Mutex::new(SharedFaultState {
        bytes: Vec::new(),
        reads: 0,
        writes: 0,
        sizes: 0,
        fail_read_on: None,
        fail_write_on: None,
        fail_size_on: None,
    }));
    let io: Box<dyn crate::stream::TiffIo> = Box::new(SharedFaultIo(std::sync::Arc::clone(&state)));
    (state, io)
}

#[test]
fn test_directory_remaining_branches_and_io_fault_sweep() {
    use std::sync::{Arc, Mutex};
    use crate::field::FieldInfo;
    use tiff_core::tags::{FIELD_CUSTOM, TIFF_VARIABLE, TiffDataType};

    // 1. Empty append mode -> size() == 0 creates a fresh TIFF header
    let mut app_doc = TiffDocument::open(Box::new(MemoryIo::new("empty_append")), "a").unwrap();
    assert_eq!(app_doc.current_directory(), crate::TIFF_NON_EXISTENT_DIR_NUMBER);
    app_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    app_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
    app_doc.write_directory().unwrap();

    // 2. Multi-sample BitsPerSample/SampleFormat (first_u16 slice branch), ImageDepth/TileDepth, is_tiled,
    // Byte rejection on SubIFD / strile tags, custom dir error path, unset_field(COMPRESSION) when already NONE,
    // Byte / Ifd tag_value_to_codec_val + vset_field / post_encode failure, print_directory write error
    let factory: Arc<dyn CodecFactory> = Arc::new(FailingFactory {
        fail_vset: true,
        fail_post_encode: true,
    });
    let (_sh_main, main_io) = shared_fault_io_ok();
    let mut doc = TiffDocument::open_with_options(
        main_io,
        "w",
        OpenOptions::default(),
        Arc::new(VecDiagnosticHandler::new()),
        Some(Arc::clone(&factory)),
    )
    .unwrap();

    let mut custom_reg = FieldRegistry::empty();
    custom_reg
        .merge_field_info(&[
            FieldInfo {
                tag: 65010,
                read_count: TIFF_VARIABLE,
                write_count: TIFF_VARIABLE,
                field_type: TiffDataType::Byte,
                field_bit: FIELD_CUSTOM,
                ok_to_change: true,
                pass_count: true,
                name: "CustomBytes".into(),
            },
            FieldInfo {
                tag: 65011,
                read_count: 1,
                write_count: 1,
                field_type: TiffDataType::Ifd,
                field_bit: FIELD_CUSTOM,
                ok_to_change: true,
                pass_count: false,
                name: "CustomIfd".into(),
            },
            FieldInfo {
                tag: 65012,
                read_count: 1,
                write_count: 1,
                field_type: TiffDataType::Short,
                field_bit: FIELD_CUSTOM,
                ok_to_change: true,
                pass_count: false,
                name: "CustomU16HintMismatch".into(),
            },
            FieldInfo {
                tag: 65013,
                read_count: 1,
                write_count: 1,
                field_type: TiffDataType::Long,
                field_bit: FIELD_CUSTOM,
                ok_to_change: true,
                pass_count: false,
                name: "CustomU32HintMismatch".into(),
            },
        ])
        .unwrap();

    assert!(!doc.is_tiled());
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![32])).unwrap();
    doc.set_field(TIFFTAG_IMAGEDEPTH, TagValue::Long(vec![4])).unwrap();
    doc.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
    doc.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![16, 16, 16])).unwrap();
    doc.set_field(TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![SAMPLEFORMAT_UINT, SAMPLEFORMAT_UINT, SAMPLEFORMAT_UINT])).unwrap();
    doc.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
    doc.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
    doc.set_field(TIFFTAG_TILEDEPTH, TagValue::Long(vec![2])).unwrap();
    assert!(doc.is_tiled());
    let geom = doc.current_dir.geometry().unwrap();
    assert_eq!(geom.bits_per_sample, 16);
    assert_eq!(geom.image_depth, 4);
    assert_eq!(geom.tile_depth, 2);

    // Byte values rejected cleanly by tag_value_to_u64_vec in TiffDirectory::set_field
    assert!(doc.set_field(TIFFTAG_SUBIFD, TagValue::Byte(vec![1])).is_err());
    assert!(doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Byte(vec![1])).is_err());
    assert!(doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Byte(vec![1])).is_err());

    // unset_field(TIFFTAG_COMPRESSION) while already COMPRESSION_NONE -> switch_codec_hooks no-op branch
    assert!(doc.unset_field(TIFFTAG_COMPRESSION));

    // Switch to COMPRESSION_LZW using FailingHooks -> hit vset_field error + post_encode error
    doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW])).unwrap();
    assert!(doc.set_field(TIFFTAG_JPEGQUALITY, TagValue::SLong(vec![80])).is_err());
    assert!(doc.write_directory().is_err()); // FailingHooks::post_encode error
    doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_NONE])).unwrap();
    doc.set_field(TIFFTAG_TILEOFFSETS, TagValue::Long(vec![512, 640, 768, 896, 1024, 1152, 1280, 1408])).unwrap();
    doc.set_field(TIFFTAG_TILEBYTECOUNTS, TagValue::Long(vec![64; 8])).unwrap();
    doc.write_directory().unwrap();

    // Custom directory exercising Byte, Ifd, Uint16/Uint32 fallback in tag_value_to_codec_val & invalid set_field
    doc.create_custom_directory(&custom_reg).unwrap();
    doc.set_field(65010, TagValue::Byte(vec![1, 2, 3])).unwrap();
    doc.set_field(65011, TagValue::Ifd(vec![42])).unwrap();
    doc.set_field(65012, TagValue::Long(vec![70_000])).unwrap();
    doc.set_field(65013, TagValue::Short(vec![1, 2])).unwrap();
    assert!(doc.set_field(65010, TagValue::Float(vec![1.0])).is_err()); // invalid type in custom dir
    assert!(doc.set_field(65099, TagValue::Short(vec![1])).is_err()); // unknown tag
    let cust_off = doc.write_custom_directory().unwrap();
    assert!(cust_off >= 8);

    // print_directory write failure on call 0 and call 1
    let mut fw0 = FailFmtWriter { fail_on: 0, writes: 0, buf: String::new() };
    assert!(doc.print_directory(&mut fw0, 0).is_err());
    let mut fw1 = FailFmtWriter { fail_on: 1, writes: 0, buf: String::new() };
    assert!(doc.print_directory(&mut fw1, 0).is_err());

    // 3. Test open('rC') with ImageWidth = 0 + striles (dir.geometry() returns Err during strip-chop check)
    let (sh_zw, zw_io) = shared_fault_io_ok();
    let mut z2 = TiffDocument::open(zw_io, "w").unwrap();
    z2.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![0])).unwrap();
    z2.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    z2.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![10])).unwrap();
    z2.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![20])).unwrap();
    z2.write_directory().unwrap();
    z2.flush().unwrap();
    let zw_bytes = sh_zw.lock().unwrap().bytes.clone();
    let zread = TiffDocument::open(mem_io_with_bytes(zw_bytes), "rC").unwrap();
    assert!(!zread.current_dir.is_strip_chopped);

    // 4. Test 'D' cached bytecount second lookup (was_uncached == false) + rewrite_field odd-length & Classic Long8 overflow
    let (sh_cog, cog_io) = shared_fault_io_ok();
    let mut cdoc = TiffDocument::open(cog_io, "w").unwrap();
    for w in [16_u32, 32_u32] {
        cdoc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w])).unwrap();
        cdoc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
        cdoc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2])).unwrap();
        cdoc.set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::Ascii(b"first_desc\0".to_vec())).unwrap();
        cdoc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![500, 600])).unwrap();
        cdoc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![100, 120])).unwrap();
        cdoc.write_directory().unwrap();
    }
    cdoc.set_directory(0).unwrap();
    cdoc.rewrite_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::Ascii(b"abcd\0".to_vec())).unwrap();
    assert!(cdoc
        .rewrite_field(
            TIFFTAG_STRIPOFFSETS,
            TagValue::Long8(vec![u64::from(u32::MAX) + 1, 2])
        )
        .is_err());
    cdoc.flush().unwrap();
    let multi_dir_bytes = sh_cog.lock().unwrap().bytes.clone();

    let mut d_doc = TiffDocument::open(mem_io_with_bytes(multi_dir_bytes.clone()), "rD").unwrap();
    assert_eq!(d_doc.get_strile_byte_count_with_err(1).unwrap(), 120);
    assert_eq!(d_doc.get_strile_byte_count_with_err(0).unwrap(), 100); // second call cached!

    // 5. Comprehensive I/O fault-injection sweep across read & write TiffDocument APIs
    for fail_i in 0..=20 {
        // open('w') write fault
        let mut fio = DirFaultIo::from_bytes(&[]);
        fio.fail_write_on = Some(fail_i);
        let _ = TiffDocument::open(Box::new(fio), "w");

        // open('r') & open('r+') read/size fault
        let mut fio = DirFaultIo::from_bytes(&multi_dir_bytes);
        fio.fail_read_on = Some(fail_i);
        let _ = TiffDocument::open(Box::new(fio), "r");

        let mut fio = DirFaultIo::from_bytes(&multi_dir_bytes);
        fio.fail_size_on = Some(fail_i);
        let _ = TiffDocument::open(Box::new(fio), "r+");
    }

    // Use SharedFaultIo backed by Arc<Mutex<SharedFaultState>> so open succeeds, then arm fault!
    let arm_and_run = |f: fn(&mut TiffDocument) -> TiffResult<()>| {
        let state = Arc::new(Mutex::new(SharedFaultState {
            bytes: multi_dir_bytes.clone(),
            reads: 0,
            writes: 0,
            sizes: 0,
            fail_read_on: None,
            fail_write_on: None,
            fail_size_on: None,
        }));
        // Probe with read, write, size faults after baseline setup
        for kind in 0..3 {
            for idx in 0..=15 {
                {
                    let mut s = state.lock().unwrap();
                    s.bytes = multi_dir_bytes.clone();
                    s.fail_read_on = None;
                    s.fail_write_on = None;
                    s.fail_size_on = None;
                }
                let mut doc = TiffDocument::open(
                    Box::new(SharedFaultIo(Arc::clone(&state))),
                    "r+",
                )
                .unwrap();
                {
                    let mut s = state.lock().unwrap();
                    s.reads = 0;
                    s.writes = 0;
                    s.sizes = 0;
                    match kind {
                        0 => s.fail_read_on = Some(idx),
                        1 => s.fail_write_on = Some(idx),
                        _ => s.fail_size_on = Some(idx),
                    }
                }
                let _ = f(&mut doc);
            }
        }
    };

    arm_and_run(|d| {
        d.read_directory()?;
        Ok(())
    });
    arm_and_run(|d| {
        d.set_directory(1)?;
        d.set_sub_directory(d.current_dir_offset())?;
        let _ = d.number_of_directories()?;
        let _ = d.last_directory();
        Ok(())
    });
    arm_and_run(|d| {
        d.set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::Ascii(b"updated_long_desc\0".to_vec()))?;
        d.checkpoint_directory()?;
        d.rewrite_directory()?;
        d.rewrite_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::Ascii(b"odd5\0".to_vec()))?;
        d.flush()?;
        Ok(())
    });
    arm_and_run(|d| {
        d.create_directory()?;
        d.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8]))?;
        d.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8]))?;
        d.write_directory()?;
        d.unlink_directory(2)?;
        Ok(())
    });
    arm_and_run(|d| {
        d.create_directory()?;
        d.defer_strile_array_writing()?;
        d.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8]))?;
        d.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8]))?;
        d.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![0, 0]))?;
        d.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![0, 0]))?;
        d.checkpoint_directory()?;
        let off = d.append_data(b"pixeldata")?;
        d.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![off as u32, (off + 4) as u32]))?;
        d.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![4, 5]))?;
        d.force_strile_array_writing()?;
        Ok(())
    });
    arm_and_run(|d| {
        d.create_exif_directory()?;
        d.set_field(EXIFTAG_EXPOSURETIME, TagValue::Rational(vec![(1, 100)]))?;
        let _ = d.write_custom_directory()?;
        Ok(())
    });
}

struct SharedFaultState {
    bytes: Vec<u8>,
    reads: usize,
    writes: usize,
    sizes: usize,
    fail_read_on: Option<usize>,
    fail_write_on: Option<usize>,
    fail_size_on: Option<usize>,
}

struct SharedFaultIo(std::sync::Arc<std::sync::Mutex<SharedFaultState>>);

impl crate::stream::TiffIo for SharedFaultIo {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        let mut s = self.0.lock().unwrap();
        let idx = s.reads;
        s.reads += 1;
        if s.fail_read_on == Some(idx) {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: "shared fault read".into(),
            });
        }
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        if start >= s.bytes.len() {
            return Ok(0);
        }
        let n = (s.bytes.len() - start).min(buf.len());
        buf[..n].copy_from_slice(&s.bytes[start..start + n]);
        Ok(n)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
        let mut s = self.0.lock().unwrap();
        let idx = s.writes;
        s.writes += 1;
        if s.fail_write_on == Some(idx) {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: "shared fault write".into(),
            });
        }
        let start = usize::try_from(offset).unwrap();
        let end = start + buf.len();
        if s.bytes.len() < end {
            s.bytes.resize(end, 0);
        }
        s.bytes[start..end].copy_from_slice(buf);
        Ok(buf.len())
    }

    fn size(&mut self) -> TiffResult<u64> {
        let mut s = self.0.lock().unwrap();
        let idx = s.sizes;
        s.sizes += 1;
        if s.fail_size_on == Some(idx) {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: "shared fault size".into(),
            });
        }
        Ok(s.bytes.len() as u64)
    }

    fn flush(&mut self) -> TiffResult<()> {
        let mut s = self.0.lock().unwrap();
        let idx = s.writes;
        s.writes += 1;
        if s.fail_write_on == Some(idx) {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: "shared fault flush".into(),
            });
        }
        Ok(())
    }
}

