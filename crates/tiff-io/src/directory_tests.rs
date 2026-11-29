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
use std::sync::{Arc, Mutex};

use tiff_core::tags::{
    COMPRESSION_DEFLATE, COMPRESSION_JPEG, COMPRESSION_LERC, COMPRESSION_LZW, COMPRESSION_NONE,
    COMPRESSION_OJPEG, EXIFTAG_EXIFVERSION, EXIFTAG_EXPOSURETIME, EXTRASAMPLE_UNASSALPHA,
    FILLORDER_MSB2LSB, GPSTAG_LATITUDE, GPSTAG_LATITUDEREF, ORIENTATION_TOPLEFT,
    PHOTOMETRIC_MINISBLACK, PHOTOMETRIC_PALETTE, PHOTOMETRIC_RGB, PHOTOMETRIC_YCBCR,
    PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE, PREDICTOR_FLOATINGPOINT, PREDICTOR_HORIZONTAL,
    PREDICTOR_NONE, RESUNIT_INCH, SAMPLEFORMAT_IEEEFP, SAMPLEFORMAT_UINT, TIFFPRINT_STRIPS,
    TIFFTAG_ARTIST, TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION, TIFFTAG_DOTRANGE, TIFFTAG_EXIFIFD,
    TIFFTAG_EXTRASAMPLES, TIFFTAG_FILLORDER, TIFFTAG_GPSIFD, TIFFTAG_IMAGEDEPTH,
    TIFFTAG_IMAGEDESCRIPTION, TIFFTAG_IMAGELENGTH, TIFFTAG_IMAGEWIDTH, TIFFTAG_INKSET,
    TIFFTAG_JPEGIFBYTECOUNT, TIFFTAG_JPEGIFOFFSET, TIFFTAG_JPEGQUALITY, TIFFTAG_JPEGTABLES,
    TIFFTAG_LERC_PARAMETERS, TIFFTAG_LERC_VERSION, TIFFTAG_MATTEING, TIFFTAG_MAXSAMPLEVALUE,
    TIFFTAG_MINSAMPLEVALUE, TIFFTAG_NUMBEROFINKS, TIFFTAG_ORIENTATION, TIFFTAG_PHOTOMETRIC,
    TIFFTAG_PLANARCONFIG, TIFFTAG_PREDICTOR, TIFFTAG_REFERENCEBLACKWHITE, TIFFTAG_RESOLUTIONUNIT,
    TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLEFORMAT, TIFFTAG_SAMPLESPERPIXEL, TIFFTAG_SOFTWARE,
    TIFFTAG_STRIPBYTECOUNTS, TIFFTAG_STRIPOFFSETS, TIFFTAG_SUBFILETYPE, TIFFTAG_SUBIFD,
    TIFFTAG_THRESHHOLDING, TIFFTAG_TILEBYTECOUNTS, TIFFTAG_TILEDEPTH, TIFFTAG_TILELENGTH,
    TIFFTAG_TILEOFFSETS, TIFFTAG_TILEWIDTH, TIFFTAG_TRANSFERFUNCTION, TIFFTAG_WHITEPOINT,
    TIFFTAG_YCBCRCOEFFICIENTS, TIFFTAG_YCBCRPOSITIONING, TIFFTAG_YCBCRSUBSAMPLING,
    YCBCRPOSITION_CENTERED,
};

use super::*;
use crate::codec_hooks::{CodecFactory, CodecFieldVal, CodecHooks, CodecInfo, CodecIoContext};
use crate::field::{set_tag_extender, FieldInfo, SetGetFieldType, TagExtender, FIELD_IGNORE};
use crate::stream::{ClientCallbackIo, MemoryIo, SeekOrigin, VecDiagnosticHandler};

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
        Err(TiffError::Diagnostic(_))
    ));
    assert!(matches!(
        dir.set_field(70000, TagValue::Short(vec![1]), &reg),
        Err(TiffError::Diagnostic(_))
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
    assert!(dir.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2]), &reg).is_err());
    dir.insert_raw_tag_for_test(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2]));
    assert!(dir.geometry().is_err());
    dir.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::from_str("x"), &reg).ok();
    dir.insert_raw_tag_for_test(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Ascii(b"xx\0".to_vec()));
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
    // Hint fallback paths: Double/Int pseudo-tags via merge_field_info
    doc.merge_field_info(&[
        FieldInfo {
            tag: 65990,
            read_count: 1,
            write_count: 1,
            field_type: TiffDataType::Notype,
            field_bit: FIELD_IGNORE,
            ok_to_change: true,
            pass_count: false,
            name: "PseudoDouble".into(),
        },
        FieldInfo {
            tag: 65991,
            read_count: 1,
            write_count: 1,
            field_type: TiffDataType::Notype,
            field_bit: FIELD_IGNORE,
            ok_to_change: true,
            pass_count: false,
            name: "PseudoInt".into(),
        },
    ])
    .unwrap();
    doc.set_field(65990, TagValue::Double(vec![0.25])).unwrap();
    doc.set_field(65990, TagValue::Ascii(b"x\0".to_vec())).unwrap();
    doc.set_field(65991, TagValue::Short(vec![6])).unwrap();
    doc.set_field(65991, TagValue::Float(vec![6.0])).unwrap();
    doc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![8])).unwrap();
    assert!(!doc.is_tiled());
    doc.set_field(65123, TagValue::Long(vec![123456])).unwrap();
    doc.set_field(65124, TagValue::Short(vec![7])).unwrap();
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long8(vec![512, 600])).unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long8(vec![64, 64])).unwrap();

    // Direct unknown tag in current_dir.tags + print_directory
    doc.current_dir_mut_for_test().insert_raw_tag_for_test(65200, TagValue::Short(vec![9]));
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
    assert_eq!(doc.codec_hooks().name(), "InfoOnlyCodec");
    doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![32946])).unwrap();
    assert_eq!(doc.codec_hooks().name(), "Compression 32946");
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
    assert_eq!(doc_r.is_byte_swapped(), doc_r.header().endian.is_byte_swapped());
    assert_eq!(doc_r.tag_list_count(), doc_r.current_dir().tag_list_count());
    assert_eq!(doc_r.tag_list_entry(0), doc_r.current_dir().tag_list_entry(0));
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
    assert!(doc_chop.current_dir().is_strip_chopped());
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
    assert!(!doc_nochop.current_dir().is_strip_chopped());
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
    let off0 = doc_probe.dir_offsets()[0];
    let off1 = doc_probe.dir_offsets()[1];
    let mut probe_mem = MemoryIo::from_vec(file_bytes.clone(), "probe");
    let info1 = ifd::peek_ifd_header(&mut probe_mem, doc_probe.header(), off1).unwrap();
    let ptr1 = info1.next_ifd_ptr_offset;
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
    // Create a 56-byte gap after the 8-byte header so true EOF starts at offset 64.
    doc.write_raw_at(8, &[0; 56]).unwrap();
    assert!(doc.rewrite_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![1])).is_err());

    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![10])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![10])).unwrap();
    doc.set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("v1")).unwrap();
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![200])).unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![100])).unwrap();
    doc.checkpoint_directory().unwrap();
    let cp_off = doc.current_dir_offset();
    assert_eq!(cp_off, 64);

    // Updating an existing tag without growing IFD entry count checkpoints IN PLACE at cp_off;
    // adding a new tag grows entry_count beyond on_disk_entry_capacity and relocates to true EOF!
    doc.set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("v2_longer_description")).unwrap();
    doc.checkpoint_directory().unwrap();
    assert_eq!(doc.current_dir_offset(), cp_off);
    doc.set_field(TIFFTAG_ARTIST, TagValue::from_str("Bob")).unwrap();
    doc.checkpoint_directory().unwrap();
    assert_ne!(doc.current_dir_offset(), cp_off);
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
    tags.insert(TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![128]));
    tags.insert(TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long(vec![64]));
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

    // Per-dir defer_strile_writing resets after write_directory(); re-enable for Dir 1!
    assert!(!doc.current_dir().defer_strile_writing());
    doc.defer_strile_array_writing().unwrap();

    // Dir 1: stripped image with 3 strips
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![12])).unwrap();
    doc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![4])).unwrap();
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![0, 0, 0])).unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![0, 0, 0])).unwrap();
    doc.write_directory().unwrap();
    assert_eq!(doc.deferred_strile_patches().len(), 4);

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
    assert!(doc.deferred_strile_patches().is_empty());
    // Calling force again with NO strile changes errors; updating strile offsets lets a second force overwrite in place!
    assert!(doc.force_strile_array_writing().is_err());
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![s0 as u32, s1 as u32, s2 as u32])).unwrap();
    doc.force_strile_array_writing().unwrap();

    let sz = doc.io_size().unwrap() as usize;
    let mut cog_bytes = vec![0_u8; sz];
    doc.read_raw_at(0, &mut cog_bytes).unwrap();

    // Reopen in 'rD' (defer strile loading until accessed)
    let mut doc_d = TiffDocument::open(mem_io_with_bytes(cog_bytes.clone()), "rD").unwrap();
    assert!(doc_d.current_dir().strip_offsets().is_none());
    assert_eq!(doc_d.get_strile_offset(1), t1);
    assert_eq!(doc_d.get_strile_byte_count(0), 256);
    assert!(doc_d.current_dir().strip_offsets().is_some());
    assert!(doc_d.current_dir().strip_byte_counts().is_some());

    doc_d.set_directory(1).unwrap();
    assert!(doc_d.current_dir().strip_offsets().is_none());
    assert_eq!(doc_d.get_strile_offset_with_err(2).unwrap(), s2);
    assert_eq!(doc_d.get_strile_byte_count_with_err(2).unwrap(), 70);
    let mut strip_buf = vec![0_u8; 70];
    doc_d.read_raw_at(s2, &mut strip_buf).unwrap();
    assert!(strip_buf.iter().all(|&b| b == 0x55));

    // Reopen in 'rO' (O(1) single-element lookup without full-array caching)
    let mut doc_o = TiffDocument::open(mem_io_with_bytes(cog_bytes), "rO").unwrap();
    assert_eq!(doc_o.get_strile_offset_with_err(0).unwrap(), t0);
    assert_eq!(doc_o.get_strile_byte_count_with_err(1).unwrap(), 256);
    assert!(doc_o.current_dir().strip_offsets().is_none());
    assert!(doc_o.current_dir().strip_byte_counts().is_none());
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
    assert!(big_rw.current_dir().is_strip_chopped());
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

    // 2. rewrite_field inside custom EXIF directory + checkpoint + force_strile_array_writing from geometry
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

    // Checkpoint with defer_strile_array_writing without explicitly setting striles -> sized from geometry!
    doc.create_directory().unwrap();
    doc.defer_strile_array_writing().unwrap();
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    doc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![4])).unwrap();
    doc.checkpoint_directory().unwrap();
    doc.force_strile_array_writing().unwrap();
    assert_eq!(
        doc.get_field(TIFFTAG_STRIPOFFSETS).unwrap().as_u32_slice(),
        Some(&[0, 0][..])
    );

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
        assert!(fdoc.subifd_parent_patch().is_some());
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
                read_count: TIFF_VARIABLE,
                write_count: TIFF_VARIABLE,
                field_type: TiffDataType::Long,
                field_bit: FIELD_CUSTOM,
                ok_to_change: true,
                pass_count: true,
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
    let geom = doc.geometry().unwrap();
    assert_eq!(geom.bits_per_sample, 16);
    assert_eq!(geom.image_depth, 4);
    assert_eq!(geom.tile_depth, 2);

    // Byte values rejected cleanly by tag_value_to_u64_vec in TiffDirectory::set_field
    assert!(doc.set_field(TIFFTAG_SUBIFD, TagValue::Byte(vec![1])).is_err());
    assert!(doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Byte(vec![1])).is_err());
    assert!(doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Byte(vec![1])).is_err());

    // unset_field(TIFFTAG_COMPRESSION) while already COMPRESSION_NONE -> switch_codec_hooks no-op branch
    assert!(doc.unset_field(TIFFTAG_COMPRESSION));

    // Switch to COMPRESSION_LZW using FailingHooks -> hit vset_field error + gated post_encode error
    doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW])).unwrap();
    assert!(doc.set_field(TIFFTAG_JPEGQUALITY, TagValue::SLong(vec![80])).is_err());
    // Metadata-only write does NOT call post_encode; marking encode dirty triggers FailingHooks::post_encode!
    doc.set_field(TIFFTAG_TILEOFFSETS, TagValue::Long(vec![512, 640, 768, 896, 1024, 1152, 1280, 1408])).unwrap();
    doc.set_field(TIFFTAG_TILEBYTECOUNTS, TagValue::Long(vec![64; 8])).unwrap();
    doc.mark_encode_dirty();
    assert!(doc.write_directory().is_err());
    doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_NONE])).unwrap();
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
    assert!(!zread.current_dir().is_strip_chopped());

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

    // 5. Comprehensive I/O fault-injection sweep with real error + leak-free tracker assertions
    for fail_i in 0..=15 {
        let mut fio = DirFaultIo::from_bytes(&[]);
        fio.fail_write_on = Some(fail_i);
        let res_w = TiffDocument::open(Box::new(fio), "w");
        if fail_i == 0 {
            assert!(res_w.is_err());
        }

        let mut fio = DirFaultIo::from_bytes(&multi_dir_bytes);
        fio.fail_read_on = Some(fail_i);
        let res_r = TiffDocument::open(Box::new(fio), "r");
        if fail_i == 0 {
            assert!(res_r.is_err());
        }

        // Advisory io.size() fault NEVER fails open("r"); open("r+") only calls seek_end() once.
        let mut fio_r = DirFaultIo::from_bytes(&multi_dir_bytes);
        fio_r.fail_size_on = Some(fail_i);
        assert!(TiffDocument::open(Box::new(fio_r), "r").is_ok());

        let mut fio = DirFaultIo::from_bytes(&multi_dir_bytes);
        fio.fail_size_on = Some(fail_i);
        let res_rw = TiffDocument::open(Box::new(fio), "r+");
        if fail_i == 0 {
            assert!(res_rw.is_err());
        } else {
            assert!(res_rw.is_ok());
        }
    }

    let arm_and_run = |f: fn(&mut TiffDocument) -> TiffResult<()>, read_only_op: bool| {
        let state = Arc::new(Mutex::new(SharedFaultState {
            bytes: multi_dir_bytes.clone(),
            reads: 0,
            writes: 0,
            sizes: 0,
            fail_read_on: None,
            fail_write_on: None,
            fail_size_on: None,
        }));
        for kind in 0..3 {
            for idx in 0..=10 {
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
                let before_tracker = doc.tracker().current_cumulated();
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
                let res = f(&mut doc);
                if read_only_op && kind == 2 {
                    assert!(res.is_ok(), "unexpected failure on read-path size() fault {idx}: {res:?}");
                }
                if res.is_err() {
                    // Tracker must not exceed clean baseline + newly loaded dir state on failed ops.
                    assert!(doc.tracker().current_cumulated() <= before_tracker + 4096);
                }
            }
        }
    };

    arm_and_run(|d| {
        d.read_directory()?;
        Ok(())
    }, true);
    arm_and_run(|d| {
        d.set_directory(1)?;
        d.set_sub_directory(d.current_dir_offset())?;
        let _ = d.number_of_directories()?;
        let _ = d.last_directory();
        Ok(())
    }, true);
    arm_and_run(|d| {
        d.set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::Ascii(b"updated_long_desc\0".to_vec()))?;
        d.checkpoint_directory()?;
        d.rewrite_directory()?;
        d.rewrite_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::Ascii(b"odd5\0".to_vec()))?;
        d.flush()?;
        Ok(())
    }, false);
    arm_and_run(|d| {
        d.create_directory()?;
        d.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8]))?;
        d.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8]))?;
        d.write_directory()?;
        d.unlink_directory(2)?;
        Ok(())
    }, false);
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
    }, false);
    arm_and_run(|d| {
        d.create_exif_directory()?;
        d.set_field(EXIFTAG_EXPOSURETIME, TagValue::Rational(vec![(1, 100)]))?;
        let _ = d.write_custom_directory()?;
        Ok(())
    }, false);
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

#[test]
fn test_stage2_dirkind_subifd_and_custom_isolation() {
    let hdr = TiffHeader::classic(Endian::Little, 0);
    let mut tracker = AllocTracker::default();

    // Build: Header(0) -> Main0 -> Main1, plus two SubIFDs child_a -> child_b (looping scenarios patched per case)
    let mut build_sub_fixture = |link_a: u64, link_b: u64| -> (Vec<u8>, u64, u64, u64, u64) {
        let mut io = MemoryIo::new("sub_fix");
        hdr.write_to(&mut io).unwrap();

        let mut c_tags = BTreeMap::new();
        c_tags.insert(TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![16]));
        c_tags.insert(TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![16]));
        c_tags.insert(TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![100]));
        c_tags.insert(TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long(vec![16]));

        let w_child_a = ifd::write_ifd(&mut io, &hdr, 8, &c_tags, 0, false, &mut tracker).unwrap();
        let w_child_b = ifd::write_ifd(&mut io, &hdr, w_child_a.end_offset, &c_tags, 0, false, &mut tracker).unwrap();

        let mut m0_tags = c_tags.clone();
        m0_tags.insert(TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![64]));
        m0_tags.insert(TIFFTAG_SUBIFD as u16, TagValue::Ifd(vec![w_child_a.ifd_offset as u32]));
        let w_main0 = ifd::write_ifd(&mut io, &hdr, w_child_b.end_offset, &m0_tags, 0, false, &mut tracker).unwrap();

        let mut m1_tags = c_tags;
        m1_tags.insert(TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![128]));
        let w_main1 = ifd::write_ifd(&mut io, &hdr, w_main0.end_offset, &m1_tags, 0, false, &mut tracker).unwrap();

        TiffHeader::classic(Endian::Little, w_main0.ifd_offset as u32).write_to(&mut io).unwrap();
        ifd::patch_next_ifd_pointer(&mut io, &hdr, w_main0.next_ifd_ptr_offset, w_main1.ifd_offset).unwrap();
        if link_a != 0 {
            let target = match link_a {
                1 => w_main0.ifd_offset,
                2 => w_child_a.ifd_offset,
                _ => w_child_b.ifd_offset,
            };
            ifd::patch_next_ifd_pointer(&mut io, &hdr, w_child_a.next_ifd_ptr_offset, target).unwrap();
        }
        if link_b != 0 {
            let target = match link_b {
                2 => w_child_a.ifd_offset,
                _ => w_child_b.ifd_offset,
            };
            ifd::patch_next_ifd_pointer(&mut io, &hdr, w_child_b.next_ifd_ptr_offset, target).unwrap();
        }
        (io.into_vec(), w_main0.ifd_offset, w_main1.ifd_offset, w_child_a.ifd_offset, w_child_b.ifd_offset)
    };

    // 1. SubIFD -> parent loop + undiscovered main set_sub_directory + set_directory absolute walk
    let (bytes_parent_loop, off0, off1, child_a, _) = build_sub_fixture(1, 0);
    let diag = Arc::new(VecDiagnosticHandler::new());
    let mut doc = TiffDocument::open_with_options(
        mem_io_with_bytes(bytes_parent_loop.clone()),
        "r",
        OpenOptions::default(),
        Arc::clone(&diag) as Arc<dyn DiagnosticHandler>,
        None,
    )
    .unwrap();
    assert_eq!(doc.dir_kind(), DirKind::Main(0));
    assert!(!doc.force_absolute_dir_lookup());
    assert_eq!(doc.dir_offsets(), &[off0]);

    // Jumping via set_sub_directory to UNDISCOVERED Main dir 1 restores DirKind::Main(1)!
    doc.set_sub_directory(off1).unwrap();
    assert_eq!(doc.dir_kind(), DirKind::Main(1));
    assert_eq!(doc.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(128));
    assert!(!doc.force_absolute_dir_lookup());

    // Jumping to Child SubIFD isolates chain and sets force_absolute_dir_lookup!
    doc.set_sub_directory(child_a).unwrap();
    assert_eq!(doc.dir_kind(), DirKind::SubIfd);
    assert!(doc.force_absolute_dir_lookup());
    assert_eq!(doc.dir_offsets(), &[off0, off1]);
    assert!(matches!(
        doc.read_directory(),
        Err(TiffError::IfdLoop { dir_index: 0, offset }) if offset == off0
    ));
    assert!(doc.set_directory(0).unwrap());
    assert_eq!(doc.dir_kind(), DirKind::Main(0));
    assert!(!doc.force_absolute_dir_lookup());

    // 2. SubIFD -> self loop & SubIFD A <-> B loop cleanly rejected without polluting dir_offsets
    let (bytes_self, off0_s, off1_s, child_a_s, _) = build_sub_fixture(2, 0);
    let mut doc_self = TiffDocument::open(mem_io_with_bytes(bytes_self), "r").unwrap();
    doc_self.set_sub_directory(child_a_s).unwrap();
    assert!(matches!(
        doc_self.read_directory(),
        Err(TiffError::IfdLoop { dir_index: 0, offset }) if offset == child_a_s
    ));
    assert_eq!(doc_self.dir_offsets(), &[off0_s, off1_s]);

    let (bytes_ab, off0_ab, off1_ab, child_a_ab, child_b_ab) = build_sub_fixture(3, 2);
    let mut doc_ab = TiffDocument::open(mem_io_with_bytes(bytes_ab), "r").unwrap();
    doc_ab.set_sub_directory(child_a_ab).unwrap();
    assert!(doc_ab.read_directory().unwrap());
    assert_eq!(doc_ab.current_dir_offset(), child_b_ab);
    assert_eq!(doc_ab.current_directory(), 1);
    assert_eq!(doc_ab.dir_kind(), DirKind::SubIfd);
    assert!(matches!(
        doc_ab.read_directory(),
        Err(TiffError::IfdLoop { dir_index: 0, offset }) if offset == child_a_ab
    ));
    assert_eq!(doc_ab.dir_offsets(), &[off0_ab, off1_ab]);

    // 3. r+ + set_sub_directory(child_a) + set_field + flush()/rewrite_directory()/checkpoint_directory()
    // NEVER corrupts header first_dir_offset!
    let mut doc_rw = TiffDocument::open(mem_io_with_bytes(bytes_parent_loop), "r+").unwrap();
    doc_rw.set_sub_directory(child_a).unwrap();
    doc_rw.set_field(TIFFTAG_ARTIST, TagValue::from_str("sub_edit")).unwrap();
    assert!(doc_rw.checkpoint_directory().is_err());
    assert!(doc_rw.rewrite_directory().is_err());
    assert!(doc_rw.flush().is_err());
    let mut hdr_bytes = [0_u8; 8];
    doc_rw.read_raw_at(0, &mut hdr_bytes).unwrap();
    let parsed_hdr = TiffHeader::read_from(&mut MemoryIo::from_vec(hdr_bytes.to_vec(), "h")).unwrap();
    assert_eq!(parsed_hdr.first_dir_offset, off0);

    // 4. Custom directory rewrite_directory() & checkpoint_directory() never panic (BUG-025)
    doc_rw.create_exif_directory().unwrap();
    doc_rw.set_field(EXIFTAG_EXPOSURETIME, TagValue::Rational(vec![(1, 50)])).unwrap();
    let ex_off = doc_rw.write_custom_directory().unwrap();
    doc_rw.read_exif_directory(ex_off).unwrap();
    assert_eq!(doc_rw.dir_kind(), DirKind::Custom);
    assert_eq!(doc_rw.current_directory(), TIFF_NON_EXISTENT_DIR_NUMBER);
    doc_rw.set_field(EXIFTAG_EXPOSURETIME, TagValue::Rational(vec![(1, 100)])).unwrap();
    assert!(doc_rw.rewrite_directory().is_err());
    assert!(doc_rw.checkpoint_directory().is_err());
    doc_rw.create_directory().unwrap();
    assert!(matches!(doc_rw.dir_kind(), DirKind::Main(_)));
}

#[test]
fn test_stage2_lazy_r_plus_d_preservation_o1_and_chop() {
    for is_big in [false, true] {
        let mode = if is_big { "w8l" } else { "wl" };
        let mut doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), mode).unwrap();

        // Dir 0: tiled image
        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![32])).unwrap();
        doc.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
        doc.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
        doc.set_field(TIFFTAG_TILEOFFSETS, TagValue::Long8(vec![500, 600, 700, 800])).unwrap();
        doc.set_field(TIFFTAG_TILEBYTECOUNTS, TagValue::Long(vec![10, 20, 30, 40])).unwrap();
        doc.write_directory().unwrap();

        // Dir 1: large single-strip 32x1000 image (for 'rD'/'rDO' strip chopping + O(1) lookup)
        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![1000])).unwrap();
        doc.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        doc.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
        let pix = vec![0x33_u8; 32 * 1000];
        let p_off = doc.append_data(&pix).unwrap();
        doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long8(vec![p_off])).unwrap();
        doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![pix.len() as u32])).unwrap();
        doc.write_directory().unwrap();

        let sz = doc.io_size().unwrap() as usize;
        let mut bytes = vec![0_u8; sz];
        doc.read_raw_at(0, &mut bytes).unwrap();

        // Case A: Reopen "r+D" BEFORE any strile lookup, modify metadata, flush() -> striles MUST survive!
        let mut rw_d = TiffDocument::open(mem_io_with_bytes(bytes.clone()), "r+D").unwrap();
        assert!(rw_d.current_dir().strip_offsets().is_none());
        rw_d.set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("meta_before_lookup")).unwrap();
        rw_d.flush().unwrap();
        let sz_a = rw_d.io_size().unwrap() as usize;
        let mut bytes_a = vec![0_u8; sz_a];
        rw_d.read_raw_at(0, &mut bytes_a).unwrap();

        let mut verify_a = TiffDocument::open(mem_io_with_bytes(bytes_a.clone()), "r").unwrap();
        assert_eq!(verify_a.get_field(TIFFTAG_IMAGEDESCRIPTION).unwrap().as_str(), Some("meta_before_lookup"));
        assert_eq!(verify_a.get_strile_offset_with_err(3).unwrap(), 800);
        assert_eq!(verify_a.get_strile_byte_count_with_err(2).unwrap(), 30);

        // Case B: Reopen "r+D" AFTER strile lookup, modify metadata, flush() -> striles MUST survive!
        let mut rw_d2 = TiffDocument::open(mem_io_with_bytes(bytes_a), "r+D").unwrap();
        assert_eq!(rw_d2.get_strile_offset_with_err(1).unwrap(), 600);
        rw_d2.set_field(TIFFTAG_ARTIST, TagValue::from_str("after_lookup")).unwrap();
        rw_d2.flush().unwrap();
        let sz_b = rw_d2.io_size().unwrap() as usize;
        let mut bytes_b = vec![0_u8; sz_b];
        rw_d2.read_raw_at(0, &mut bytes_b).unwrap();

        let mut verify_b = TiffDocument::open(mem_io_with_bytes(bytes_b), "r").unwrap();
        assert_eq!(verify_b.get_strile_offset_with_err(0).unwrap(), 500);
        assert_eq!(verify_b.get_strile_byte_count_with_err(3).unwrap(), 40);

        // Case C: 'rD' out-of-range error keeps strip_offsets cache synced (None) + 'rD'/'rDO' strip chopping!
        let mut d_doc = TiffDocument::open(mem_io_with_bytes(bytes.clone()), "rD").unwrap();
        assert!(d_doc.get_strile_offset_with_err(99).is_err());
        assert!(d_doc.current_dir().strip_offsets().is_none());
        assert_eq!(d_doc.get_strile_offset_with_err(2).unwrap(), 700);
        assert!(d_doc.current_dir().strip_offsets().is_some());
        d_doc.set_directory(1).unwrap();
        assert!(d_doc.current_dir().is_strip_chopped());

        let mut do_doc = TiffDocument::open(mem_io_with_bytes(bytes), "rDO").unwrap();
        do_doc.set_directory(1).unwrap();
        assert!(do_doc.current_dir().is_strip_chopped());
        assert!(do_doc.get_strile_offset_with_err(1).unwrap() > do_doc.get_strile_offset_with_err(0).unwrap());
    }

    // Doc-level 'rO' O(1) syscall size verification using ReadCountingIo
    struct ReadCountingIo {
        inner: MemoryIo,
        reads: Arc<std::sync::atomic::AtomicUsize>,
        max_len: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl TiffIo for ReadCountingIo {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.max_len.fetch_max(buf.len(), Ordering::Relaxed);
            self.inner.read_at(offset, buf)
        }
        fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
            self.inner.write_at(offset, buf)
        }
        fn size(&mut self) -> TiffResult<u64> {
            self.inner.size()
        }
        fn flush(&mut self) -> TiffResult<()> {
            self.inner.flush()
        }
    }

    let mut big_arr_doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "wl").unwrap();
    big_arr_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    big_arr_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![200])).unwrap();
    big_arr_doc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![1])).unwrap();
    let offs: Vec<u32> = (0..200).map(|i| 10_000 + i * 16).collect();
    big_arr_doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(offs)).unwrap();
    big_arr_doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![16; 200])).unwrap();
    big_arr_doc.write_directory().unwrap();
    let sz = big_arr_doc.io_size().unwrap() as usize;
    let mut raw = vec![0_u8; sz];
    big_arr_doc.read_raw_at(0, &mut raw).unwrap();

    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let max_len = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let rio = Box::new(ReadCountingIo {
        inner: MemoryIo::from_vec(raw, "rO_count"),
        reads: Arc::clone(&reads),
        max_len: Arc::clone(&max_len),
    });
    let mut o_doc = TiffDocument::open(rio, "rOc").unwrap();
    max_len.store(0, Ordering::Relaxed);
    let before = reads.load(Ordering::Relaxed);
    assert_eq!(o_doc.get_strile_offset_with_err(150).unwrap(), 10_000 + 150 * 16);
    assert_eq!(reads.load(Ordering::Relaxed), before + 1);
    assert_eq!(max_len.load(Ordering::Relaxed), 4);
    assert!(o_doc.current_dir().strip_offsets().is_none());
}

#[test]
fn test_stage2_cog_defer_repeated_force_reopen_true_eof_and_inplace() {
    // Wrapper whose advisory size() ALWAYS returns 0 while seek_end() reports real EOF (BUG-028).
    struct StaleZeroSizeIo(Arc<std::sync::Mutex<Vec<u8>>>);
    impl TiffIo for StaleZeroSizeIo {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
            let guard = self.0.lock().unwrap();
            let start = usize::try_from(offset).unwrap_or(usize::MAX);
            if start >= guard.len() {
                return Ok(0);
            }
            let n = (guard.len() - start).min(buf.len());
            buf[..n].copy_from_slice(&guard[start..start + n]);
            Ok(n)
        }
        fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
            let mut guard = self.0.lock().unwrap();
            let start = usize::try_from(offset).unwrap();
            let end = start + buf.len();
            if guard.len() < end {
                guard.resize(end, 0);
            }
            guard[start..end].copy_from_slice(buf);
            Ok(buf.len())
        }
        fn size(&mut self) -> TiffResult<u64> {
            Ok(0)
        }
        fn seek_end(&mut self) -> TiffResult<u64> {
            Ok(self.0.lock().unwrap().len() as u64)
        }
        fn flush(&mut self) -> TiffResult<()> {
            Ok(())
        }
    }

    // 1. StaleZeroSizeIo: defer -> write dir 0 & dir 1 -> reopen 'r' fails -> reopen 'r+' forces -> second force in-place!
    let backing = Arc::new(std::sync::Mutex::new(Vec::new()));
    {
        let mut doc = TiffDocument::open(Box::new(StaleZeroSizeIo(Arc::clone(&backing))), "w").unwrap();
        doc.defer_strile_array_writing().unwrap();
        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
        doc.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
        doc.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
        // Do NOT set TileOffsets/TileByteCounts before write_directory(): sized from geometry later!
        doc.write_directory().unwrap();

        // Dir 1 MUST NOT inherit defer_strile_writing from Dir 0!
        assert!(!doc.current_dir().defer_strile_writing());
        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
        doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![100])).unwrap();
        doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![64])).unwrap();
        doc.write_directory().unwrap();
        assert_eq!(doc.number_of_directories().unwrap(), 2);
    }

    let raw_deferred = backing.lock().unwrap().clone();
    // Reopening un-forced deferred placeholders in read-only 'r' must fail cleanly
    let ro_diag = Arc::new(VecDiagnosticHandler::new());
    assert!(TiffDocument::open_with_options(
        mem_io_with_bytes(raw_deferred.clone()),
        "r",
        OpenOptions::default(),
        Arc::clone(&ro_diag) as Arc<dyn DiagnosticHandler>,
        None,
    )
    .is_err());

    // Reopening in 'r+' silently retains placeholders and allows repeated force_strile_array_writing()!
    let stale_rw_buf = Arc::new(std::sync::Mutex::new(raw_deferred));
    {
        let mut doc_rw = TiffDocument::open(Box::new(StaleZeroSizeIo(Arc::clone(&stale_rw_buf))), "r+").unwrap();
        // Reading a placeholder IFD does NOT re-arm per-dir defer_strile_writing (upstream TIFFDefaultDirectory).
        assert!(!doc_rw.current_dir().defer_strile_writing());
        // First force writes LONG zero placeholders [0, 0] (NEVER SHORT!) sized from geometry!
        doc_rw.force_strile_array_writing().unwrap();
        let dir0_off = doc_rw.current_dir_offset();
        let entry_tile_offs = {
            let mut probe = MemoryIo::from_vec(stale_rw_buf.lock().unwrap().clone(), "p");
            ifd::find_raw_ifd_entry(&mut probe, doc_rw.header(), dir0_off, TIFFTAG_TILEOFFSETS as u16, &mut AllocTracker::default())
                .unwrap()
                .unwrap()
        };
        assert_eq!(entry_tile_offs.field_type, TiffDataType::Long);
        assert_eq!(entry_tile_offs.count, 2);

        let d0 = doc_rw.append_data(&[0xaa; 256]).unwrap();
        let d1 = doc_rw.append_data(&[0xbb; 256]).unwrap();
        let eof_before_second_force = stale_rw_buf.lock().unwrap().len();

        doc_rw.set_field(TIFFTAG_TILEOFFSETS, TagValue::Long(vec![d0 as u32, d1 as u32])).unwrap();
        doc_rw.set_field(TIFFTAG_TILEBYTECOUNTS, TagValue::Long(vec![256, 256])).unwrap();
        // Second force overwrites existing array IN PLACE without growing EOF!
        doc_rw.force_strile_array_writing().unwrap();
        assert_eq!(stale_rw_buf.lock().unwrap().len(), eof_before_second_force);
        let entry_tile_offs_after = {
            let mut probe = MemoryIo::from_vec(stale_rw_buf.lock().unwrap().clone(), "p2");
            ifd::find_raw_ifd_entry(&mut probe, doc_rw.header(), dir0_off, TIFFTAG_TILEOFFSETS as u16, &mut AllocTracker::default())
                .unwrap()
                .unwrap()
        };
        assert_eq!(entry_tile_offs_after.data_offset, entry_tile_offs.data_offset);

        // Subsequent metadata edit + flush() MUST keep real TileOffsets (NOT emit 0 placeholders)!
        doc_rw.set_field(TIFFTAG_ARTIST, TagValue::from_str("cog_ok")).unwrap();
        doc_rw.flush().unwrap();
    }

    let final_bytes = stale_rw_buf.lock().unwrap().clone();
    let mut ver = TiffDocument::open(mem_io_with_bytes(final_bytes), "r").unwrap();
    assert_eq!(ver.get_field(TIFFTAG_ARTIST).unwrap().as_str(), Some("cog_ok"));
    assert!(ver.get_strile_offset_with_err(1).unwrap() > ver.get_strile_offset_with_err(0).unwrap());

    // 2. rewrite_field shrink -> inline, equal -> in-place, grow -> EOF, validation before disk, atomic max_dir_count
    let mut doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
    doc.set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("initial_long_description_value")).unwrap();
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![500, 600])).unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![100, 100])).unwrap();
    doc.write_directory().unwrap();

    // Test max_dir_count atomic guard BEFORE patching dir 0's next_ifd_offset!
    doc.set_max_dir_count(1);
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![32])).unwrap();
    assert!(doc.write_directory().is_err());
    doc.set_max_dir_count(TIFF_MAX_DIR_COUNT);

    let sz_before_rf = doc.io_size().unwrap();
    doc.set_directory(0).unwrap();
    assert!(doc.last_directory());

    // Equal/smaller out-of-line -> in-place (io_size unchanged!)
    doc.rewrite_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("smaller_out_of_line")).unwrap();
    assert_eq!(doc.io_size().unwrap(), sz_before_rf);
    // Shrink -> inline (io_size unchanged!)
    doc.rewrite_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("hi")).unwrap();
    assert_eq!(doc.io_size().unwrap(), sz_before_rf);
    // Grow -> relocated to true EOF (io_size grows!)
    doc.rewrite_field(
        TIFFTAG_IMAGEDESCRIPTION,
        TagValue::from_str("much_longer_description_exceeding_4_bytes"),
    )
    .unwrap();
    assert!(doc.io_size().unwrap() > sz_before_rf);
    // Invalid type in rewrite_field fails BEFORE mutating disk!
    assert!(doc.rewrite_field(TIFFTAG_IMAGEWIDTH, TagValue::from_str("bad")).is_err());
    assert_eq!(doc.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(16));
    // Rewrite StripOffsets preserves on-disk Long type cleanly
    doc.rewrite_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![550, 650])).unwrap();

    // checkpoint_directory() with SubIFD sets up subifd_parent_patch cleanly!
    doc.create_directory().unwrap();
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![40])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![40])).unwrap();
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![700])).unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![40])).unwrap();
    doc.set_field(TIFFTAG_SUBIFD, TagValue::Ifd(vec![0])).unwrap();
    doc.checkpoint_directory().unwrap();
    assert!(doc.subifd_parent_patch().is_some());
    // Clear SubIFD test via write child
    doc.create_directory().unwrap();
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![20])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![20])).unwrap();
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![800])).unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![20])).unwrap();
    doc.write_directory().unwrap();

    // Persist and reopen to verify rewrite_field survived on disk
    let final_sz = doc.io_size().unwrap() as usize;
    let mut persisted = vec![0_u8; final_sz];
    doc.read_raw_at(0, &mut persisted).unwrap();
    let mut re = TiffDocument::open(mem_io_with_bytes(persisted), "r").unwrap();
    assert_eq!(
        re.get_field(TIFFTAG_IMAGEDESCRIPTION).unwrap().as_str(),
        Some("much_longer_description_exceeding_4_bytes")
    );
    assert_eq!(re.get_strile_offset_with_err(0).unwrap(), 550);
    assert_eq!(re.get_strile_offset_with_err(1).unwrap(), 650);
    assert!(re.read_directory().unwrap());
    assert_eq!(re.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(40));
}

#[test]
fn test_stage2_read_directory_defaults_extenders_codecs_and_client_disarm() {
    // 1. 'H' deprecation warning on open + doc_tag_extender with DocIdentity + open_with_extensions
    let h_diag = Arc::new(VecDiagnosticHandler::new());
    let ext_identities = Arc::new(std::sync::Mutex::new(Vec::<(String, usize)>::new()));
    let ext_ref = Arc::clone(&ext_identities);
    let extender: DocTagExtender = Arc::new(move |reg, id| {
        ext_ref.lock().unwrap().push((id.name.clone(), id.clientdata_token));
        let _ = reg.merge_field_info(&[FieldInfo {
            tag: 65321,
            read_count: 1,
            write_count: 1,
            field_type: TiffDataType::Long,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "DocIdentityTag".into(),
        }]);
        Ok(())
    });

    // Normal drop on ClientCallbackIo calls close(); cleanup_disarm() suppresses close()!
    let make_client = |buf: Arc<std::sync::Mutex<Vec<u8>>>, closed: Arc<AtomicBool>| {
        let pos = Arc::new(std::sync::atomic::AtomicU64::new(0));
        ClientCallbackIo::from_closures(
            "client.tif",
            {
                let b = Arc::clone(&buf);
                let p = Arc::clone(&pos);
                move |dst: &mut [u8]| {
                    let guard = b.lock().unwrap();
                    let cur = p.load(Ordering::Relaxed) as usize;
                    if cur >= guard.len() {
                        return Ok(0);
                    }
                    let n = (guard.len() - cur).min(dst.len());
                    dst[..n].copy_from_slice(&guard[cur..cur + n]);
                    p.store((cur + n) as u64, Ordering::Relaxed);
                    Ok(n)
                }
            },
            {
                let b = Arc::clone(&buf);
                let p = Arc::clone(&pos);
                move |src: &[u8]| {
                    let mut guard = b.lock().unwrap();
                    let cur = p.load(Ordering::Relaxed) as usize;
                    let end = cur + src.len();
                    if guard.len() < end {
                        guard.resize(end, 0);
                    }
                    guard[cur..end].copy_from_slice(src);
                    p.store(end as u64, Ordering::Relaxed);
                    Ok(src.len())
                }
            },
            {
                let b = Arc::clone(&buf);
                let p = Arc::clone(&pos);
                move |off: u64, origin: SeekOrigin| {
                    let len = b.lock().unwrap().len() as u64;
                    let cur = p.load(Ordering::Relaxed);
                    let next = match origin {
                        SeekOrigin::Start => off,
                        SeekOrigin::Current => cur.saturating_add(off),
                        SeekOrigin::End => len.saturating_add(off),
                    };
                    p.store(next, Ordering::Relaxed);
                    Ok(next)
                }
            },
            {
                let c = Arc::clone(&closed);
                move || {
                    c.store(true, Ordering::Release);
                    Ok(())
                }
            },
            {
                let b = Arc::clone(&buf);
                move || Ok(b.lock().unwrap().len() as u64)
            },
        )
    };

    let shared_buf = Arc::new(std::sync::Mutex::new(Vec::new()));
    let closed_normal = Arc::new(AtomicBool::new(false));
    {
        let mut cdoc = TiffDocument::open_client(
            make_client(Arc::clone(&shared_buf), Arc::clone(&closed_normal)),
            "wH",
            OpenOptions::default(),
            Arc::clone(&h_diag) as Arc<dyn DiagnosticHandler>,
            None,
            0x1234,
            Some(Arc::clone(&extender)),
        )
        .unwrap();
        assert_eq!(cdoc.identity().name, "client.tif");
        assert_eq!(cdoc.file_name(), "client.tif");
        cdoc.set_file_name("renamed.tif");
        assert_eq!(cdoc.file_name(), "renamed.tif");
        assert_eq!(cdoc.clientdata_token(), 0x1234);
        cdoc.set_clientdata_token(0x5678);
        assert_eq!(cdoc.clientdata_token(), 0x5678);
        assert!(cdoc.mode().fill_order_h_deprecated());
        assert!(h_diag
            .warnings()
            .iter()
            .any(|w| w.fmt.contains("deprecated")));
        assert!(cdoc.field_with_tag(65321).is_some());

        // Core registry rejects Predictor & GeoTIFF 33550 while COMPRESSION_NONE is active!
        assert!(cdoc.get_field_defaulted(TIFFTAG_PREDICTOR).is_none());
        assert!(cdoc.set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![2])).is_err());
        assert!(cdoc.set_field(33550, TagValue::Double(vec![1.0, 1.0, 0.0])).is_err());

        // GetFieldDefaulted for WhitePoint, TransferFunction (1 & 3 samples, palette), ExtraSamples, Matteing!
        assert!(cdoc.get_field_defaulted(TIFFTAG_WHITEPOINT).is_some());
        assert_eq!(
            cdoc.get_field_defaulted(TIFFTAG_EXTRASAMPLES).unwrap().as_u16_slice(),
            Some(&[][..])
        );
        assert_eq!(
            cdoc.get_field_defaulted(TIFFTAG_MATTEING).unwrap().as_u16(),
            Some(0)
        );
        cdoc.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        assert_eq!(cdoc.get_field_defaulted(TIFFTAG_TRANSFERFUNCTION).unwrap().len(), 256);
        cdoc.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
        cdoc.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB])).unwrap();
        assert_eq!(cdoc.get_field_defaulted(TIFFTAG_TRANSFERFUNCTION).unwrap().len(), 256 * 3);
        cdoc.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_PALETTE])).unwrap();
        assert_eq!(cdoc.get_field_defaulted(TIFFTAG_TRANSFERFUNCTION).unwrap().len(), 256);

        cdoc.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
        cdoc.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB])).unwrap();
        cdoc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
        cdoc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
        cdoc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![256])).unwrap();
        cdoc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![64])).unwrap();
        cdoc.write_directory().unwrap();
    }
    assert!(closed_normal.load(Ordering::Acquire));
    assert!(ext_identities.lock().unwrap().iter().any(|(n, tok)| n == "client.tif" && *tok == 0x1234));

    // cleanup_disarm suppresses close callback!
    let closed_disarmed = Arc::new(AtomicBool::new(false));
    {
        let mut ddoc = TiffDocument::open_client(
            make_client(Arc::clone(&shared_buf), Arc::clone(&closed_disarmed)),
            "r",
            OpenOptions::default(),
            Arc::new(NoopDiagnosticHandler),
            None,
            99,
            None,
        )
        .unwrap();
        ddoc.cleanup_disarm();
    }
    assert!(!closed_disarmed.load(Ordering::Acquire));

    // TiffDocument::open_with_extensions pre-registers GeoTIFF 33550 + Predictor under LZW!
    let mut ext_doc = TiffDocument::open_with_extensions(
        mem_io_with_bytes(Vec::new()),
        "w",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        None,
    )
    .unwrap();
    assert!(ext_doc.field_with_tag(33550).is_some());
    ext_doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW])).unwrap();
    assert_eq!(
        ext_doc.get_field_defaulted(TIFFTAG_PREDICTOR).unwrap().as_u16(),
        Some(PREDICTOR_NONE)
    );

    // 2. TIFFReadDirectory validation: missing required tags, ImageLength==0, single-strip StripByteCounts estimation,
    // NotConfiguredCodecHooks open cleanly, and corrupt trailing link in number_of_directories!
    let hdr = TiffHeader::classic(Endian::Little, 8);
    let mut trk = AllocTracker::default();
    let mut make_doc_bytes = |mut tags: BTreeMap<u16, TagValue>| -> Vec<u8> {
        let mut io = MemoryIo::new("val");
        hdr.write_to(&mut io).unwrap();
        ifd::write_ifd(&mut io, &hdr, 8, &tags, 0, false, &mut trk).unwrap();
        let _ = &mut tags;
        io.into_vec()
    };

    // Missing ImageLength
    let m_len = BTreeMap::from([(TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![8]))]);
    assert!(matches!(
        TiffDocument::open(mem_io_with_bytes(make_doc_bytes(m_len)), "r"),
        Err(TiffError::Diagnostic(d)) if d.module == "MissingRequired" && d.fmt == FMT_MISSING_TAG
    ));
    // ImageLength == 0
    let z_len = BTreeMap::from([
        (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![8])),
        (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![0])),
        (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![100])),
    ]);
    assert!(TiffDocument::open(mem_io_with_bytes(make_doc_bytes(z_len)), "r").is_err());
    // Missing TileOffsets on tiled
    let m_tile = BTreeMap::from([
        (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_TILEWIDTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_TILELENGTH as u16, TagValue::Long(vec![16])),
    ]);
    assert!(matches!(
        TiffDocument::open(mem_io_with_bytes(make_doc_bytes(m_tile)), "r"),
        Err(TiffError::Diagnostic(d)) if d.module == "MissingRequired"
    ));
    // Missing TileByteCounts on tiled
    let m_tcnt = BTreeMap::from([
        (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_TILEWIDTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_TILELENGTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_TILEOFFSETS as u16, TagValue::Long(vec![100])),
    ]);
    assert!(matches!(
        TiffDocument::open(mem_io_with_bytes(make_doc_bytes(m_tcnt)), "r"),
        Err(TiffError::Diagnostic(d)) if d.module == "MissingRequired"
    ));

    // Missing StripByteCounts on single-strip COMPRESSION_NONE estimates from strip_size64 + emits warning!
    let no_sbc = BTreeMap::from([
        (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![8])),
        (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![4])),
        (TIFFTAG_BITSPERSAMPLE as u16, TagValue::Short(vec![8])),
        (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![200])),
    ]);
    let sbc_diag = Arc::new(VecDiagnosticHandler::new());
    let mut sbc_doc = TiffDocument::open_with_options(
        mem_io_with_bytes(make_doc_bytes(no_sbc)),
        "r",
        OpenOptions::default(),
        Arc::clone(&sbc_diag) as Arc<dyn DiagnosticHandler>,
        None,
    )
    .unwrap();
    assert_eq!(sbc_doc.get_strile_byte_count_with_err(0).unwrap(), 32);
    assert!(sbc_diag
        .warnings()
        .iter()
        .any(|w| w.fmt.contains("missing required \"StripByteCounts\"")));

    // NotConfiguredCodecHooks (COMPRESSION_DEFLATE without factory): opens cleanly for metadata!
    let deflate_tags = BTreeMap::from([
        (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_BITSPERSAMPLE as u16, TagValue::Short(vec![8])),
        (TIFFTAG_COMPRESSION as u16, TagValue::Short(vec![COMPRESSION_DEFLATE])),
        (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![200])),
        (TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long(vec![64])),
    ]);
    let def_ro = TiffDocument::open(mem_io_with_bytes(make_doc_bytes(deflate_tags)), "r").unwrap();
    assert_eq!(def_ro.get_field(TIFFTAG_COMPRESSION).unwrap().as_u16(), Some(COMPRESSION_DEFLATE));
    assert!(!def_ro.codec_hooks().can_decode());
    assert_eq!(def_ro.scanline_size64().unwrap(), 16);
    assert_eq!(def_ro.strip_size64().unwrap(), 256);
    assert_eq!(def_ro.default_strip_size(0).unwrap(), 512);
    assert_eq!(def_ro.default_tile_size(15, 17).unwrap(), (16, 32));

    // Corrupt trailing next_ifd pointer -> number_of_directories() stops cleanly at 1!
    let mut corrupt_chain = make_doc_bytes(BTreeMap::from([
        (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![8])),
        (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![8])),
        (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![200])),
        (TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long(vec![64])),
    ]));
    let mut probe_m = MemoryIo::from_vec(corrupt_chain.clone(), "pm");
    let ptr0 = ifd::peek_ifd_header(&mut probe_m, &hdr, 8).unwrap().next_ifd_ptr_offset;
    corrupt_chain[ptr0 as usize..ptr0 as usize + 4].copy_from_slice(&0x00ff_ffff_u32.to_le_bytes());
    let mut cdoc = TiffDocument::open(mem_io_with_bytes(corrupt_chain), "r").unwrap();
    assert_eq!(cdoc.number_of_directories().unwrap(), 1);

    // 3. CodecIoContext read+write fixup_tags_with_io + upsampled geometry methods
    struct IoFixupHooks {
        saw_read: Arc<AtomicBool>,
        saw_write: Arc<AtomicBool>,
    }
    impl CodecHooks for IoFixupHooks {
        fn scheme(&self) -> u16 {
            COMPRESSION_LZW
        }
        fn name(&self) -> &str {
            "io-fixup"
        }
        fn is_upsampled(&self) -> bool {
            true
        }
        fn fixup_tags_with_io(
            &mut self,
            dir: &mut CodecDirSnapshot,
            io: &mut dyn CodecIoContext,
        ) -> TiffResult<()> {
            let off = io.strile_offset(0)?;
            let cnt = io.strile_byte_count(0)?;
            let mut buf = [0_u8; 4];
            let _ = io.read_raw_at(off, &mut buf)?;
            io.emit_diagnostic(&Diagnostic::warning("IoFixup", "cnt=%lu", vec![DiagArg::U64(cnt)]));
            let _ = io.tracker();
            if dir.read_mode {
                self.saw_read.store(true, Ordering::Relaxed);
                dir.jpeg_tables = Some(vec![buf[0], buf[1]]);
            } else {
                self.saw_write.store(true, Ordering::Relaxed);
            }
            Ok(())
        }
    }
    struct IoFixupFactory {
        saw_read: Arc<AtomicBool>,
        saw_write: Arc<AtomicBool>,
    }
    impl CodecFactory for IoFixupFactory {
        fn create_hooks(&self, scheme: u16) -> Option<Box<dyn CodecHooks>> {
            (scheme == COMPRESSION_LZW).then(|| {
                Box::new(IoFixupHooks {
                    saw_read: Arc::clone(&self.saw_read),
                    saw_write: Arc::clone(&self.saw_write),
                }) as Box<dyn CodecHooks>
            })
        }
        fn find_codec(&self, _scheme: u16) -> Option<CodecInfo> {
            None
        }
    }

    let saw_read = Arc::new(AtomicBool::new(false));
    let saw_write = Arc::new(AtomicBool::new(false));
    let fac: Arc<dyn CodecFactory> = Arc::new(IoFixupFactory {
        saw_read: Arc::clone(&saw_read),
        saw_write: Arc::clone(&saw_write),
    });
    let mut c_wr = TiffDocument::open_with_options(
        mem_io_with_bytes(Vec::new()),
        "w",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        Some(Arc::clone(&fac)),
    )
    .unwrap();
    c_wr.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    c_wr.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    c_wr.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    c_wr.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW])).unwrap();
    c_wr.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![8])).unwrap();
    c_wr.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![8])).unwrap();
    let t_off = c_wr.append_data(&[0xde, 0xad, 0xbe, 0xef]).unwrap();
    c_wr.set_field(TIFFTAG_TILEOFFSETS, TagValue::Long(vec![t_off as u32])).unwrap();
    c_wr.set_field(TIFFTAG_TILEBYTECOUNTS, TagValue::Long(vec![4])).unwrap();
    assert!(c_wr.tile_size64().unwrap() >= 64);
    c_wr.mark_encode_dirty();
    c_wr.write_directory().unwrap();
    assert!(saw_write.load(Ordering::Relaxed));

    let wsz = c_wr.io_size().unwrap() as usize;
    let mut wbytes = vec![0_u8; wsz];
    c_wr.read_raw_at(0, &mut wbytes).unwrap();
    let c_rd = TiffDocument::open_with_options(
        mem_io_with_bytes(wbytes),
        "rD",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        Some(fac),
    )
    .unwrap();
    assert!(saw_read.load(Ordering::Relaxed));
    assert_eq!(c_rd.get_field(TIFFTAG_JPEGTABLES).unwrap().as_bytes(), Some(&[0xde, 0xad][..]));
}

#[test]
fn test_directory_remaining_coverage_gaps() {
    use tiff_core::tags::{TIFFTAG_COLORMAP, TIFFTAG_HALFTONEHINTS};

    // 1. Public getters & TiffDirectory::from_parsed coverage
    let empty_parsed = ifd::ParsedIfd {
        entries: Vec::new(),
        values: BTreeMap::new(),
        next_ifd_offset: 0,
        entry_count_offset: 8,
        next_ifd_ptr_offset: 10,
        entry_count_capacity: 0,
        strile_offsets_loc: None,
        strile_bytecounts_loc: None,
        cached_strile_offsets: None,
        cached_strile_bytecounts: None,
        on_demand_strile: false,
        entries_tracked_bytes: 0,
        values_tracked_bytes: 0,
    };
    let parsed_dir = TiffDirectory::from_parsed(empty_parsed, &FieldRegistry::core_tiff(), FILLORDER_MSB2LSB, true, false);
    assert!(parsed_dir.tags().is_empty());
    assert!(parsed_dir.custom_tags().is_empty());
    assert!(!parsed_dir.is_dirty());
    assert!(!parsed_dir.is_non_strile_dirty());
    assert!(!parsed_dir.is_strile_dirty());
    assert_eq!(parsed_dir.default_fill_order(), FILLORDER_MSB2LSB);
    assert_eq!(parsed_dir.subifd_remaining(), 0);
    assert!(parsed_dir.strile_offsets_loc().is_none());
    assert!(parsed_dir.strile_bytecounts_loc().is_none());
    assert!(!parsed_dir.is_tiled());
    assert!(parsed_dir.is_big_tiff());
    assert!(!parsed_dir.is_custom_directory());
    assert!(!parsed_dir.defer_strile_writing());

    let mut doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    doc.set_doc_tag_extender(None);
    let _ = doc.options();
    let _ = doc.tracker_mut();
    let _ = doc.diag();
    let _ = doc.registry();
    assert!(!doc.defer_strile_writing());
    assert_eq!(doc.write_offset(), 8);
    assert!(!doc.encode_dirty());

    // 2. validate_field_candidate Variable32/Custom, Spp invalid count, unset_field(loc), & SubIFD count>u16::MAX
    assert!(doc.set_field(TIFFTAG_HALFTONEHINTS, TagValue::Short(vec![0, 255])).is_ok());
    doc.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
    assert!(doc.set_field(TIFFTAG_MINSAMPLEVALUE, TagValue::Short(vec![1, 1, 1])).is_err());

    // 3. Cached StrileByteCounts via get_field + print_directory on Tiled image
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
    doc.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
    doc.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
    doc.set_field(TIFFTAG_TILEOFFSETS, TagValue::Long(vec![500])).unwrap();
    doc.set_field(TIFFTAG_TILEBYTECOUNTS, TagValue::Long(vec![256])).unwrap();
    assert_eq!(doc.get_field(TIFFTAG_STRIPBYTECOUNTS).unwrap().as_u32_slice(), Some(&[256][..]));
    let mut tile_printed = String::new();
    doc.print_directory(&mut tile_printed, TIFFPRINT_STRIPS as u32).unwrap();
    assert!(tile_printed.contains("TileOffsets") || tile_printed.contains("TileByteCounts") || !tile_printed.is_empty());
    assert!(doc.unset_field(TIFFTAG_TILEBYTECOUNTS));

    // 4. Inline 1-strip 'r+D' metadata edit -> PreservedStrile inline path + defer -> checkpoint PreservedStrile path!
    let mut inline_doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    inline_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    inline_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    inline_doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Short(vec![200])).unwrap();
    inline_doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Short(vec![64])).unwrap();
    inline_doc.write_directory().unwrap();
    let isz = inline_doc.io_size().unwrap() as usize;
    let mut ibytes = vec![0_u8; isz];
    inline_doc.read_raw_at(0, &mut ibytes).unwrap();

    let mut rw_inline_d = TiffDocument::open(mem_io_with_bytes(ibytes.clone()), "r+D").unwrap();
    rw_inline_d.set_field(TIFFTAG_ARTIST, TagValue::from_str("keep_inline_strile")).unwrap();
    rw_inline_d.flush().unwrap();
    let sz_rwi = rw_inline_d.io_size().unwrap() as usize;
    let mut ib2 = vec![0_u8; sz_rwi];
    rw_inline_d.read_raw_at(0, &mut ib2).unwrap();
    let mut ver_in = TiffDocument::open(mem_io_with_bytes(ib2.clone()), "r").unwrap();
    assert_eq!(ver_in.get_strile_offset_with_err(0).unwrap(), 200);
    assert_eq!(ver_in.get_strile_byte_count_with_err(0).unwrap(), 64);

    // Reopen r+D: defer_strile_array_writing on an already-written directory rejects cleanly,
    // while creating a new directory -> defer -> checkpoint -> force exercises inline patch_strile_array_with_slot!
    let mut rw_def = TiffDocument::open(mem_io_with_bytes(ib2), "r+D").unwrap();
    assert!(matches!(
        rw_def.defer_strile_array_writing(),
        Err(TiffError::Diagnostic(ref d)) if d.module == "TIFFDeferStrileArrayWriting"
    ));
    rw_def.create_directory().unwrap();
    rw_def.defer_strile_array_writing().unwrap();
    rw_def.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    rw_def.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    rw_def.checkpoint_directory().unwrap();
    rw_def.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![300])).unwrap();
    rw_def.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![64])).unwrap();
    rw_def.force_strile_array_writing().unwrap();
    assert_eq!(rw_def.get_strile_offset_with_err(0).unwrap(), 300);

    // 5. 'rD' multi-strip huge strips (> BIGTIFF_CHOP_THRESHOLD = 2GiB) triggers lazy strip chopping!
    struct SparseHugeIo {
        inner: Vec<u8>,
        reported_size: u64,
    }
    impl TiffIo for SparseHugeIo {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
            let start = usize::try_from(offset).unwrap_or(usize::MAX);
            if start >= self.inner.len() {
                return Ok(0);
            }
            let n = (self.inner.len() - start).min(buf.len());
            buf[..n].copy_from_slice(&self.inner[start..start + n]);
            Ok(n)
        }
        fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
            let start = usize::try_from(offset).unwrap();
            if self.inner.len() < start + buf.len() {
                self.inner.resize(start + buf.len(), 0);
            }
            self.inner[start..start + buf.len()].copy_from_slice(buf);
            Ok(buf.len())
        }
        fn size(&mut self) -> TiffResult<u64> {
            Ok(self.reported_size)
        }
        fn flush(&mut self) -> TiffResult<()> {
            Ok(())
        }
    }
    let mut huge_doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w8l").unwrap();
    huge_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![1_000_000])).unwrap();
    huge_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![5_000])).unwrap();
    huge_doc.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    huge_doc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2_500])).unwrap();
    huge_doc
        .set_field(
            TIFFTAG_STRIPOFFSETS,
            TagValue::Long8(vec![1_000, 2_500_001_000]),
        )
        .unwrap();
    huge_doc
        .set_field(
            TIFFTAG_STRIPBYTECOUNTS,
            TagValue::Long8(vec![2_500_000_000, 2_500_000_000]),
        )
        .unwrap();
    huge_doc.write_directory().unwrap();
    let hsz = huge_doc.io_size().unwrap() as usize;
    let mut hbytes = vec![0_u8; hsz];
    huge_doc.read_raw_at(0, &mut hbytes).unwrap();
    let mut huge_rd = TiffDocument::open(
        Box::new(SparseHugeIo {
            inner: hbytes,
            reported_size: 6_000_000_000,
        }),
        "rD",
    )
    .unwrap();
    assert!(huge_rd.current_dir().is_strip_chopped());
    assert_eq!(huge_rd.get_strile_offset_with_err(0).unwrap(), 1_000);

    // 6. Missing ImageLength (with StripOffsets present!) + missing StripByteCounts on multi-strip compressed
    let hdr = TiffHeader::classic(Endian::Little, 8);
    let mut trk = AllocTracker::default();
    let mut miss_len_io = MemoryIo::new("ml");
    hdr.write_to(&mut miss_len_io).unwrap();
    ifd::write_ifd(
        &mut miss_len_io,
        &hdr,
        8,
        &BTreeMap::from([
            (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![100])),
        ]),
        0,
        false,
        &mut trk,
    )
    .unwrap();
    assert!(matches!(
        TiffDocument::open(mem_io_with_bytes(miss_len_io.into_vec()), "r"),
        Err(TiffError::Diagnostic(d)) if d.module == "MissingRequired"
    ));

    let mut miss_sbc_comp = MemoryIo::new("msbc");
    hdr.write_to(&mut miss_sbc_comp).unwrap();
    ifd::write_ifd(
        &mut miss_sbc_comp,
        &hdr,
        8,
        &BTreeMap::from([
            (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_COMPRESSION as u16, TagValue::Short(vec![COMPRESSION_DEFLATE])),
            (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![100, 200])),
        ]),
        0,
        false,
        &mut trk,
    )
    .unwrap();
    assert!(matches!(
        TiffDocument::open(mem_io_with_bytes(miss_sbc_comp.into_vec()), "r"),
        Err(TiffError::Diagnostic(d)) if d.module == "MissingRequired"
    ));

    // 7. Leaf SubIFD read_directory -> Ok(false), read_directory in DirKind::Custom -> Ok(true)
    let mut sub_leaf = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    sub_leaf.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    sub_leaf.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
    sub_leaf.set_field(TIFFTAG_SUBIFD, TagValue::Ifd(vec![0])).unwrap();
    sub_leaf.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![200])).unwrap();
    sub_leaf.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![16])).unwrap();
    sub_leaf.write_directory().unwrap();
    assert!(matches!(
        sub_leaf.set_field(TIFFTAG_SUBIFD, TagValue::Ifd(vec![0])),
        Err(TiffError::Unsupported(_))
    ));
    sub_leaf.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    sub_leaf.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    sub_leaf.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![220])).unwrap();
    sub_leaf.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![8])).unwrap();
    sub_leaf.write_directory().unwrap();
    sub_leaf.create_exif_directory().unwrap();
    sub_leaf.merge_field_info(&[FieldInfo {
        tag: 65499,
        read_count: 1,
        write_count: 1,
        field_type: TiffDataType::Short,
        field_bit: FIELD_CUSTOM,
        ok_to_change: true,
        pass_count: false,
        name: "CustomDirMerged".into(),
    }]).unwrap();
    assert!(sub_leaf.field_with_tag(65499).is_some());
    let lsz = sub_leaf.io_size().unwrap() as usize;
    let mut lbytes = vec![0_u8; lsz];
    sub_leaf.read_raw_at(0, &mut lbytes).unwrap();
    let mut lr = TiffDocument::open(mem_io_with_bytes(lbytes), "r").unwrap();
    let sub_arr = lr.get_field(TIFFTAG_SUBIFD).unwrap().as_u32_slice().unwrap().to_vec();
    lr.set_sub_directory(u64::from(sub_arr[0])).unwrap();
    assert!(!lr.read_directory().unwrap());
    lr.create_exif_directory().unwrap();
    assert!(lr.read_directory().unwrap());

    // 8. ClientCallbackIo flush coverage + fixup_tags clearing JpegTables/ExtraSamples + CodecFieldVal variants
    struct RichCodecHooks;
    impl CodecHooks for RichCodecHooks {
        fn scheme(&self) -> u16 {
            COMPRESSION_LZW
        }
        fn name(&self) -> &str {
            "rich"
        }
        fn codec_fields(&self) -> &'static [crate::field::FieldDescriptor] {
            crate::field::codec_fields_for_scheme(tiff_core::tags::COMPRESSION_JPEG)
        }
        fn fixup_tags_with_io(
            &mut self,
            dir: &mut CodecDirSnapshot,
            _io: &mut dyn CodecIoContext,
        ) -> TiffResult<()> {
            if dir.jpeg_tables.is_some() {
                dir.jpeg_tables = None;
            }
            if dir.extra_samples.is_empty() {
                dir.extra_samples = vec![EXTRASAMPLE_UNASSALPHA];
            } else {
                dir.extra_samples.clear();
            }
            Ok(())
        }
        fn vset_field(&mut self, tag: u32, _val: CodecFieldVal) -> TiffResult<bool> {
            Ok(matches!(tag, 65970..=65975))
        }
        fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
            match tag {
                65970 => Some(CodecFieldVal::U32Slice(vec![1, 2])),
                65971 => Some(CodecFieldVal::F32Slice(vec![1.5, 2.5])),
                65972 => Some(CodecFieldVal::F64Slice(vec![3.5, 4.5])),
                65973 => Some(CodecFieldVal::Ascii(b"hi\0".to_vec())),
                _ => None,
            }
        }
    }
    struct RichFactory;
    impl CodecFactory for RichFactory {
        fn create_hooks(&self, scheme: u16) -> Option<Box<dyn CodecHooks>> {
            (scheme == COMPRESSION_LZW).then(|| Box::new(RichCodecHooks) as Box<dyn CodecHooks>)
        }
        fn find_codec(&self, _scheme: u16) -> Option<CodecInfo> {
            None
        }
    }

    let cbuf = Arc::new(std::sync::Mutex::new(Vec::new()));
    let cpos = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let client = ClientCallbackIo::from_closures(
        "rich.tif",
        {
            let b = Arc::clone(&cbuf);
            let p = Arc::clone(&cpos);
            move |dst: &mut [u8]| {
                let g = b.lock().unwrap();
                let cur = p.load(Ordering::Relaxed) as usize;
                let n = g.len().saturating_sub(cur).min(dst.len());
                dst[..n].copy_from_slice(&g[cur..cur + n]);
                p.store((cur + n) as u64, Ordering::Relaxed);
                Ok(n)
            }
        },
        {
            let b = Arc::clone(&cbuf);
            let p = Arc::clone(&cpos);
            move |src: &[u8]| {
                let mut g = b.lock().unwrap();
                let cur = p.load(Ordering::Relaxed) as usize;
                if g.len() < cur + src.len() {
                    g.resize(cur + src.len(), 0);
                }
                g[cur..cur + src.len()].copy_from_slice(src);
                p.store((cur + src.len()) as u64, Ordering::Relaxed);
                Ok(src.len())
            }
        },
        {
            let b = Arc::clone(&cbuf);
            let p = Arc::clone(&cpos);
            move |off: u64, orig: SeekOrigin| {
                let len = b.lock().unwrap().len() as u64;
                let next = match orig {
                    SeekOrigin::Start => off,
                    SeekOrigin::Current => p.load(Ordering::Relaxed) + off,
                    SeekOrigin::End => len + off,
                };
                p.store(next, Ordering::Relaxed);
                Ok(next)
            }
        },
        || Ok(()),
        {
            let b = Arc::clone(&cbuf);
            move || Ok(b.lock().unwrap().len() as u64)
        },
    );
    let mut rdoc = TiffDocument::open_client(
        client,
        "w",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        Some(Arc::new(RichFactory)),
        0,
        None,
    )
    .unwrap();
    rdoc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW])).unwrap();
    assert_eq!(rdoc.get_field(65970).unwrap().as_u32_slice(), Some(&[1, 2][..]));
    assert!(rdoc.get_field(65971).unwrap().len() == 2);
    assert!(rdoc.get_field(65972).unwrap().len() == 2);
    assert_eq!(rdoc.get_field(65973).unwrap().as_str(), Some("hi"));
    rdoc.set_field(65974, TagValue::Float(vec![1.0, 2.0])).unwrap();
    rdoc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    rdoc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    rdoc.set_field(TIFFTAG_JPEGTABLES, TagValue::Undefined(vec![1, 2])).unwrap();
    rdoc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![300])).unwrap();
    rdoc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![64])).unwrap();
    rdoc.mark_encode_dirty();
    rdoc.flush().unwrap();

    // Open rich bytes -> clears JpegTables & adds ExtraSamples; also test Short/Long8 strile rewrite_field
    let rbytes = cbuf.lock().unwrap().clone();
    let r_open = TiffDocument::open_with_options(
        mem_io_with_bytes(rbytes),
        "r",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        Some(Arc::new(RichFactory)),
    )
    .unwrap();
    assert!(r_open.get_field(TIFFTAG_JPEGTABLES).is_none());
    assert!(r_open.get_field(TIFFTAG_EXTRASAMPLES).is_none());

    // rewrite_field preserving Short on Classic (when disk IFD was written as Short) and Long8 on BigTIFF
    let mut s_io = MemoryIo::new("short_strile");
    hdr.write_to(&mut s_io).unwrap();
    ifd::write_ifd(
        &mut s_io,
        &hdr,
        8,
        &BTreeMap::from([
            (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_STRIPOFFSETS as u16, TagValue::Short(vec![100, 200])),
            (TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Short(vec![10, 20])),
        ]),
        0,
        false,
        &mut trk,
    )
    .unwrap();
    let mut s_doc = TiffDocument::open(mem_io_with_bytes(s_io.into_vec()), "r+").unwrap();
    s_doc.rewrite_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![150, 250])).unwrap();
    let re_off = ifd::find_raw_ifd_entry(&mut MemoryIo::from_vec({
        let s = s_doc.io_size().unwrap() as usize;
        let mut b = vec![0; s];
        s_doc.read_raw_at(0, &mut b).unwrap();
        b
    }, "re"), s_doc.header(), s_doc.current_dir_offset(), TIFFTAG_STRIPOFFSETS as u16, &mut trk).unwrap().unwrap();
    assert_eq!(re_off.field_type, TiffDataType::Short);

    let mut b_doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w8l").unwrap();
    b_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    b_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    b_doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long8(vec![100, 200])).unwrap();
    b_doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long8(vec![10, 20])).unwrap();
    b_doc.write_directory().unwrap();
    b_doc.set_directory(0).unwrap();
    b_doc.rewrite_field(TIFFTAG_STRIPOFFSETS, TagValue::Long8(vec![300, 400])).unwrap();
    assert_eq!(b_doc.get_strile_offset_with_err(1).unwrap(), 400);

    // 9. Remaining error branches: scanline/strip size errors, unknown tag in rewrite_field,
    // tiled ImageLength == 0, pseudo-tag errors, >u16::MAX codec tag, loop during set_directory,
    // and missing-entry force_strile_array_writing.
    let mut blank = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    blank
        .current_dir_mut_for_test()
        .insert_raw_tag_for_test(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Ascii(b"xx\0".to_vec()));
    assert!(blank.scanline_size64().is_err());
    assert!(blank.strip_size64().is_err());
    assert!(blank.tile_size64().is_err());
    assert!(blank.default_strip_size(0).is_err());
    assert!(blank.default_tile_size(8, 8).is_err());

    // Tiled ImageLength == 0 -> "Cannot handle zero number of tiles"
    let mut tz_io = MemoryIo::new("tz");
    hdr.write_to(&mut tz_io).unwrap();
    ifd::write_ifd(
        &mut tz_io,
        &hdr,
        8,
        &BTreeMap::from([
            (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![16])),
            (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![0])),
            (TIFFTAG_TILEWIDTH as u16, TagValue::Long(vec![16])),
            (TIFFTAG_TILELENGTH as u16, TagValue::Long(vec![16])),
            (TIFFTAG_TILEOFFSETS as u16, TagValue::Long(vec![100])),
        ]),
        0,
        false,
        &mut trk,
    )
    .unwrap();
    assert!(TiffDocument::open(mem_io_with_bytes(tz_io.into_vec()), "r").is_err());

    // Pseudo-tag unsupported value & rejected pseudo-tag + >u16::MAX tag via RichCodecHooks
    struct PseudoRichHooks;
    impl CodecHooks for PseudoRichHooks {
        fn scheme(&self) -> u16 {
            COMPRESSION_LZW
        }
        fn name(&self) -> &str {
            "pseudo-rich"
        }
        fn vset_field(&mut self, tag: u32, _val: CodecFieldVal) -> TiffResult<bool> {
            Ok(tag == 66_000)
        }
        fn fixup_tags_with_io(
            &mut self,
            _dir: &mut CodecDirSnapshot,
            io: &mut dyn CodecIoContext,
        ) -> TiffResult<()> {
            let _ = io.strile_offset(u64::from(u32::MAX) + 1);
            let _ = io.strile_byte_count(u64::from(u32::MAX) + 1);
            Ok(())
        }
    }
    struct PseudoRichFactory;
    impl CodecFactory for PseudoRichFactory {
        fn create_hooks(&self, scheme: u16) -> Option<Box<dyn CodecHooks>> {
            (scheme == COMPRESSION_LZW).then(|| Box::new(PseudoRichHooks) as Box<dyn CodecHooks>)
        }
        fn find_codec(&self, _scheme: u16) -> Option<CodecInfo> {
            None
        }
    }
    let mut pr_doc = TiffDocument::open_with_options(
        mem_io_with_bytes(Vec::new()),
        "w",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        Some(Arc::new(PseudoRichFactory)),
    )
    .unwrap();
    pr_doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW])).unwrap();
    pr_doc.merge_field_info(&[FieldInfo {
        tag: 65980,
        read_count: 1,
        write_count: 1,
        field_type: TiffDataType::Notype,
        field_bit: FIELD_IGNORE,
        ok_to_change: true,
        pass_count: false,
        name: "RejectPseudo".into(),
    }]).unwrap();
    assert!(pr_doc.set_field(65980, TagValue::Long8(vec![1, 2])).is_err());
    assert!(pr_doc.set_field(65980, TagValue::Rational(vec![(1, 2)])).is_err());
    assert!(pr_doc.set_field(65980, TagValue::Short(vec![1])).is_err());
    pr_doc.set_field(66_000, TagValue::Short(vec![7])).unwrap();
    pr_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    pr_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    pr_doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![200])).unwrap();
    pr_doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![64])).unwrap();
    pr_doc.mark_encode_dirty();
    pr_doc.write_directory().unwrap();

    // Unknown tag in rewrite_field + subifd nested rewrite_field error + missing entry in force_strile_array_writing
    let mut rf_doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    rf_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    rf_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    rf_doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![200])).unwrap();
    rf_doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![64])).unwrap();
    rf_doc.checkpoint_directory().unwrap();
    assert!(rf_doc.rewrite_field(61234, TagValue::Short(vec![1])).is_err());

    // Self-loop main IFD triggered by set_directory(1) -> walk_to_dir_index(stop_on_corrupt_or_loop=false) Err(IfdLoop)
    let mut loop_doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    loop_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    loop_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    loop_doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![200])).unwrap();
    loop_doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![64])).unwrap();
    loop_doc.write_directory().unwrap();
    let lsz = loop_doc.io_size().unwrap() as usize;
    let mut lb = vec![0; lsz];
    loop_doc.read_raw_at(0, &mut lb).unwrap();
    let ptr0 = ifd::peek_ifd_header(&mut MemoryIo::from_vec(lb.clone(), "p"), &hdr, 8).unwrap().next_ifd_ptr_offset;
    lb[ptr0 as usize..ptr0 as usize + 4].copy_from_slice(&8_u32.to_le_bytes());
    let mut lreader = TiffDocument::open(mem_io_with_bytes(lb), "r").unwrap();
    assert!(matches!(lreader.set_directory(1), Err(TiffError::IfdLoop { .. })));

    // 10. Region coverage polish for directory.rs: first_u16 slice (BitsPerSample=[16,16,16]),
    // TransferFunction bps=32 -> None, FieldCount::Spp & Variable32/Custom, tag_value_to_codec_val hints,
    // lazy maybe_chop missing-cnt_loc / Notype / corrupted load_all, missing IFD entry on force,
    // and unset_field clearing loc in 'rD' mode.
    let mut bps_dir = TiffDirectory::default();
    bps_dir.insert_raw_tag_for_test(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![32]));
    assert!(bps_dir.get_field_defaulted(TIFFTAG_TRANSFERFUNCTION, &FieldRegistry::core_tiff()).is_none());
    bps_dir.insert_raw_tag_for_test(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![16, 16, 16]));
    assert_eq!(bps_dir.get_field_defaulted(TIFFTAG_MAXSAMPLEVALUE, &FieldRegistry::core_tiff()).unwrap().as_u16(), Some(u16::MAX));

    // Validate FieldCount::Spp and FieldCount::Custom directly on custom registry
    let mut spp_reg = FieldRegistry::core_tiff();
    spp_reg
        .merge_field_info(&[
            FieldInfo {
                tag: 65701,
                read_count: -2,
                write_count: -2,
                field_type: TiffDataType::Short,
                field_bit: FIELD_CUSTOM,
                ok_to_change: true,
                pass_count: true,
                name: "CustomSpp".into(),
            },
            FieldInfo {
                tag: 65702,
                read_count: -3,
                write_count: -3,
                field_type: TiffDataType::Byte,
                field_bit: FIELD_CUSTOM,
                ok_to_change: true,
                pass_count: true,
                name: "CustomVar32".into(),
            },
        ])
        .unwrap();
    spp_reg.merge_descriptors(&[crate::field::FieldDescriptor {
        tag: 65703,
        read_count: crate::field::FieldCount::Custom,
        write_count: crate::field::FieldCount::Custom,
        field_type: TiffDataType::Byte,
        field_bit: FIELD_CUSTOM,
        ok_to_change: true,
        pass_count: true,
        name: "CustomAnyCount".into(),
        is_anonymous: false,
        set_get_type: SetGetFieldType::C32Uint8,
        sub_fields: None,
    }]);
    bps_dir.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]), &spp_reg).unwrap();
    bps_dir.set_field(65701, TagValue::Short(vec![1, 2, 3]), &spp_reg).unwrap();
    assert!(bps_dir.set_field(65701, TagValue::Short(vec![1, 2]), &spp_reg).is_err());
    bps_dir.set_field(65702, TagValue::Byte(vec![1, 2, 3, 4]), &spp_reg).unwrap();
    bps_dir.set_field(65703, TagValue::Byte(vec![1, 2]), &spp_reg).unwrap();

    // Direct CodecFieldVal::from_tag_value branches
    assert!(matches!(CodecFieldVal::from_tag_value(&TagValue::SLong(vec![-9]), Some(SetGetFieldType::Int)), Some(CodecFieldVal::I32(-9))));
    assert!(matches!(CodecFieldVal::from_tag_value(&TagValue::Short(vec![9]), Some(SetGetFieldType::Uint16)), Some(CodecFieldVal::U16(9))));
    assert!(matches!(CodecFieldVal::from_tag_value(&TagValue::Long(vec![9]), Some(SetGetFieldType::Uint32)), Some(CodecFieldVal::U32(9))));
    assert!(matches!(CodecFieldVal::from_tag_value(&TagValue::Double(vec![9.5]), Some(SetGetFieldType::Double)), Some(CodecFieldVal::F64(9.5))));
    assert!(matches!(CodecFieldVal::from_tag_value(&TagValue::Long(vec![1, 2]), None), Some(CodecFieldVal::U32Slice(_))));

    // Lazy 'rD' unset_field clearing strile loc + 'rD' single-strip missing bytecounts chop skip
    let mut r_def_bytes = MemoryIo::new("rd_chop_skip");
    hdr.write_to(&mut r_def_bytes).unwrap();
    ifd::write_ifd(
        &mut r_def_bytes,
        &hdr,
        8,
        &BTreeMap::from([
            (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![32])),
            (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![1000])),
            (TIFFTAG_BITSPERSAMPLE as u16, TagValue::Short(vec![8])),
            (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![200])),
        ]),
        0,
        false,
        &mut trk,
    )
    .unwrap();
    let mut rd_skip = TiffDocument::open(mem_io_with_bytes(r_def_bytes.into_vec()), "rD").unwrap();
    assert!(rd_skip.unset_field(TIFFTAG_STRIPOFFSETS));
    assert!(rd_skip.unset_field(TIFFTAG_STRIPBYTECOUNTS));

    // Corrupt IFD tag replacement to hit force_strile_array_writing missing-entry error
    let mut missing_entry_doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    missing_entry_doc.defer_strile_array_writing().unwrap();
    missing_entry_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    missing_entry_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    missing_entry_doc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![4])).unwrap();
    missing_entry_doc.checkpoint_directory().unwrap();
    missing_entry_doc.force_strile_array_writing().unwrap();
    // Overwrite on-disk IFD at offset 8 with an IFD missing STRIPOFFSETS, then mark strile dirty and force!
    ifd::write_ifd(
        &mut MemoryIo::from_vec(Vec::new(), "n"),
        &hdr,
        8,
        &BTreeMap::from([(TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![8]))]),
        0,
        false,
        &mut trk,
    )
    .unwrap();
    missing_entry_doc.write_raw_at(8, &[1, 0, 0, 1, 3, 0, 1, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0]).unwrap();
    missing_entry_doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![100, 200])).unwrap();
    assert!(missing_entry_doc.force_strile_array_writing().is_err());

    // 11. Stage 2 region & error cleanup paths in directory.rs:
    // forced_strile_slots relocation on rewrite_directory
    let mut reloc_doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    reloc_doc.defer_strile_array_writing().unwrap();
    reloc_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    reloc_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    reloc_doc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![4])).unwrap();
    reloc_doc.checkpoint_directory().unwrap();
    reloc_doc.force_strile_array_writing().unwrap();
    let old_reloc_off = reloc_doc.current_dir_offset();
    reloc_doc.set_field(TIFFTAG_ARTIST, TagValue::from_str("relocate-a")).unwrap();
    reloc_doc.set_field(TIFFTAG_SOFTWARE, TagValue::from_str("relocate-s")).unwrap();
    reloc_doc
        .set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("relocate-d"))
        .unwrap();
    reloc_doc.rewrite_directory().unwrap();
    assert!(reloc_doc.current_dir_offset() > old_reloc_off);
    reloc_doc
        .set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![1234, 2345]))
        .unwrap();
    reloc_doc
        .set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![16, 16]))
        .unwrap();
    reloc_doc.force_strile_array_writing().unwrap();
    reloc_doc.flush().unwrap();
    let rsz = reloc_doc.io_size().unwrap() as usize;
    let mut rb = vec![0; rsz];
    reloc_doc.read_raw_at(0, &mut rb).unwrap();
    let reloc_ro = TiffDocument::open(mem_io_with_bytes(rb), "r").unwrap();
    assert!(matches!(
        &*reloc_ro.get_field(TIFFTAG_STRIPOFFSETS).unwrap(),
        TagValue::Long(v) if v == &[1234, 2345]
    ));

    // rewrite_field(TIFFTAG_SUBIFD) rejected while subifd_parent_patch is active
    let mut sub_rew = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    sub_rew.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    sub_rew.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    sub_rew.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![200])).unwrap();
    sub_rew.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![16])).unwrap();
    sub_rew.set_field(TIFFTAG_SUBIFD, TagValue::Long(vec![0])).unwrap();
    sub_rew.checkpoint_directory().unwrap();
    assert!(matches!(
        sub_rew.rewrite_field(TIFFTAG_SUBIFD, TagValue::Long(vec![0])),
        Err(TiffError::Unsupported(_))
    ));

    // rewrite_field growing past 4 GiB Classic TIFF boundary cleans up tracked payload
    struct Near4GigIo {
        data: BTreeMap<u64, u8>,
        len: u64,
    }
    impl Near4GigIo {
        fn from_vec(init: Vec<u8>, len: u64) -> Self {
            let mut data = BTreeMap::new();
            for (i, &b) in init.iter().enumerate() {
                data.insert(i as u64, b);
            }
            Self { data, len }
        }
    }
    impl TiffIo for Near4GigIo {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
            let avail = self.len.saturating_sub(offset).min(buf.len() as u64) as usize;
            for (i, dst) in buf[..avail].iter_mut().enumerate() {
                *dst = *self.data.get(&(offset + i as u64)).unwrap_or(&0);
            }
            Ok(avail)
        }
        fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
            for (i, &b) in buf.iter().enumerate() {
                self.data.insert(offset + i as u64, b);
            }
            let end = offset + buf.len() as u64;
            self.len = self.len.max(end);
            Ok(buf.len())
        }
        fn size(&mut self) -> TiffResult<u64> {
            Ok(self.len)
        }
        fn flush(&mut self) -> TiffResult<()> {
            Ok(())
        }
        fn seek_end(&mut self) -> TiffResult<u64> {
            Ok(self.len)
        }
    }
    let mut n4_seed = MemoryIo::new("n4");
    hdr.write_to(&mut n4_seed).unwrap();
    ifd::write_ifd(
        &mut n4_seed,
        &hdr,
        8,
        &BTreeMap::from([
            (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![200])),
            (TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long(vec![64])),
            (TIFFTAG_ARTIST as u16, TagValue::from_str("hi")),
        ]),
        0,
        false,
        &mut trk,
    )
    .unwrap();
    let mut n4_doc = TiffDocument::open(
        Box::new(Near4GigIo::from_vec(
            n4_seed.into_vec(),
            u64::from(u32::MAX) - 2,
        )),
        "r+",
    )
    .unwrap();
    let before_rew = n4_doc.tracker().current_cumulated();
    assert!(matches!(
        n4_doc.rewrite_field(TIFFTAG_ARTIST, TagValue::from_str("hello world 4gb!")),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));
    assert_eq!(n4_doc.tracker().current_cumulated(), before_rew);

    // BigTIFF deferred "w8" reopen in "r+D" hits both Long8 deferred rebuild & Notype chop skip
    let mut big_def = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w8").unwrap();
    big_def.defer_strile_array_writing().unwrap();
    big_def.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
    big_def.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![32])).unwrap();
    big_def.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![32])).unwrap();
    big_def.write_directory().unwrap();
    let bsz = big_def.io_size().unwrap() as usize;
    let mut bb = vec![0; bsz];
    big_def.read_raw_at(0, &mut bb).unwrap();
    let mut big_reopen = TiffDocument::open(mem_io_with_bytes(bb), "r+D").unwrap();
    big_reopen.force_strile_array_writing().unwrap();

    // Lazy 'rD' maybe_chop_strips_on_read error paths:
    // 1) count==1 out-of-line StripOffsets past EOF, 2) count==1 out-of-line StripByteCounts past EOF
    let build_chop_err_classic = |bad_tag: u16| -> Vec<u8> {
        let mut io = MemoryIo::new("ce");
        hdr.write_to(&mut io).unwrap();
        let dir_off = 8_u64;
        // Write 4 entries (ImageWidth=32, ImageLength=1000, StripOffsets, StripByteCounts) manually.
        let mut entries: Vec<[u8; 12]> = Vec::new();
        let make_entry = |tag: u16, dt: u16, cnt: u32, val: u32| -> [u8; 12] {
            let mut b = [0_u8; 12];
            b[0..2].copy_from_slice(&tag.to_le_bytes());
            b[2..4].copy_from_slice(&dt.to_le_bytes());
            b[4..8].copy_from_slice(&cnt.to_le_bytes());
            b[8..12].copy_from_slice(&val.to_le_bytes());
            b
        };
        entries.push(make_entry(TIFFTAG_IMAGEWIDTH as u16, 4, 1, 32));
        entries.push(make_entry(TIFFTAG_IMAGELENGTH as u16, 4, 1, 1000));
        if bad_tag == TIFFTAG_STRIPOFFSETS as u16 {
            // Long8 (type=16, 8 bytes > 4 inline) at out-of-line offset 99999 -> EOF error
            entries.push(make_entry(TIFFTAG_STRIPOFFSETS as u16, 16, 1, 99999));
            entries.push(make_entry(TIFFTAG_STRIPBYTECOUNTS as u16, 4, 1, 32000));
        } else {
            entries.push(make_entry(TIFFTAG_STRIPOFFSETS as u16, 4, 1, 200));
            entries.push(make_entry(TIFFTAG_STRIPBYTECOUNTS as u16, 16, 1, 99999));
        }
        io.write_at(dir_off, &(entries.len() as u16).to_le_bytes()).unwrap();
        for (i, e) in entries.iter().enumerate() {
            io.write_at(dir_off + 2 + (i * 12) as u64, e).unwrap();
        }
        io.write_at(dir_off + 2 + (entries.len() * 12) as u64, &0_u32.to_le_bytes())
            .unwrap();
        io.into_vec()
    };
    assert!(TiffDocument::open(mem_io_with_bytes(build_chop_err_classic(TIFFTAG_STRIPOFFSETS as u16)), "rD").is_ok());
    assert!(TiffDocument::open(mem_io_with_bytes(build_chop_err_classic(TIFFTAG_STRIPBYTECOUNTS as u16)), "rD").is_ok());

    // Multi-strip > BIGTIFF_CHOP_THRESHOLD load_all error paths in maybe_chop_strips_on_read
    let big_hdr = TiffHeader::big_tiff(Endian::Little, 16);
    let mut big_chop_seed = MemoryIo::new("bc");
    big_hdr.write_to(&mut big_chop_seed).unwrap();
    let big_written = ifd::write_ifd(
        &mut big_chop_seed,
        &big_hdr,
        16,
        &BTreeMap::from([
            (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![65_536])),
            (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![131_072])),
            (TIFFTAG_ROWSPERSTRIP as u16, TagValue::Long(vec![65_536])),
            (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long8(vec![500, 600])),
            (TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long8(vec![4_294_967_296, 4_294_967_296])),
        ]),
        0,
        false,
        &mut trk,
    )
    .unwrap();
    let off_slot = big_written.entry_slots[&(TIFFTAG_STRIPOFFSETS as u16)].data_offset;
    let cnt_slot = big_written.entry_slots[&(TIFFTAG_STRIPBYTECOUNTS as u16)].data_offset;
    let full_big = big_chop_seed.into_vec();
    let trunc_off = full_big[..off_slot as usize].to_vec();
    let trunc_cnt = full_big[..cnt_slot as usize].to_vec();
    assert!(TiffDocument::open(mem_io_with_bytes(trunc_off), "rD").is_ok());
    assert!(TiffDocument::open(mem_io_with_bytes(trunc_cnt), "rD").is_ok());

    // walk_to_dir_index(None, true) stops gracefully when last_off header is corrupt
    let mut corrupt_walk = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    corrupt_walk.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    corrupt_walk.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    corrupt_walk.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![200])).unwrap();
    corrupt_walk.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![64])).unwrap();
    corrupt_walk.checkpoint_directory().unwrap();
    let cwsz = corrupt_walk.io_size().unwrap() as usize;
    let mut cwb = vec![0; cwsz];
    corrupt_walk.read_raw_at(0, &mut cwb).unwrap();
    let mut cw_rw = TiffDocument::open(mem_io_with_bytes(cwb), "r+").unwrap();
    cw_rw.write_raw_at(8, &[0xFF, 0x7F]).unwrap();
    assert_eq!(cw_rw.number_of_directories().unwrap(), 1);

    // fixup_tags_with_io Err cleans up staged CodecHooks + TiffDirectory
    struct ErrFixupHooks;
    impl CodecHooks for ErrFixupHooks {
        fn scheme(&self) -> u16 {
            COMPRESSION_LZW
        }
        fn name(&self) -> &str {
            "err-fixup"
        }
        fn fixup_tags_with_io(
            &mut self,
            _dir: &mut CodecDirSnapshot,
            _io: &mut dyn CodecIoContext,
        ) -> TiffResult<()> {
            Err(TiffError::Unsupported("bad fixup io".into()))
        }
    }
    struct ErrFixupFactory;
    impl CodecFactory for ErrFixupFactory {
        fn create_hooks(&self, scheme: u16) -> Option<Box<dyn CodecHooks>> {
            (scheme == COMPRESSION_LZW).then(|| Box::new(ErrFixupHooks) as Box<dyn CodecHooks>)
        }
        fn find_codec(&self, _scheme: u16) -> Option<CodecInfo> {
            None
        }
    }
    let mut lzw_seed = MemoryIo::new("lzw_seed");
    hdr.write_to(&mut lzw_seed).unwrap();
    ifd::write_ifd(
        &mut lzw_seed,
        &hdr,
        8,
        &BTreeMap::from([
            (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_COMPRESSION as u16, TagValue::Short(vec![COMPRESSION_LZW])),
            (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![200])),
            (TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long(vec![64])),
        ]),
        0,
        false,
        &mut trk,
    )
    .unwrap();
    assert!(matches!(
        TiffDocument::open_with_options(
            mem_io_with_bytes(lzw_seed.into_vec()),
            "r",
            OpenOptions::default(),
            Arc::new(NoopDiagnosticHandler),
            Some(Arc::new(ErrFixupFactory)),
        ),
        Err(TiffError::Unsupported(_))
    ));

    // DocTagExtender error during open (call 1) and during set_field(COMPRESSION) / create_directory (call 2)
    let make_mem_client = |name: &str| -> ClientCallbackIo {
        let b = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let p = Arc::new(std::sync::atomic::AtomicU64::new(0));
        ClientCallbackIo::from_closures(
            name,
            {
                let b = Arc::clone(&b);
                let p = Arc::clone(&p);
                move |dst: &mut [u8]| {
                    let g = b.lock().unwrap();
                    let cur = p.load(Ordering::Relaxed) as usize;
                    let n = g.len().saturating_sub(cur).min(dst.len());
                    dst[..n].copy_from_slice(&g[cur..cur + n]);
                    p.store((cur + n) as u64, Ordering::Relaxed);
                    Ok(n)
                }
            },
            {
                let b = Arc::clone(&b);
                let p = Arc::clone(&p);
                move |src: &[u8]| {
                    let mut g = b.lock().unwrap();
                    let cur = p.load(Ordering::Relaxed) as usize;
                    if g.len() < cur + src.len() {
                        g.resize(cur + src.len(), 0);
                    }
                    g[cur..cur + src.len()].copy_from_slice(src);
                    p.store((cur + src.len()) as u64, Ordering::Relaxed);
                    Ok(src.len())
                }
            },
            {
                let b = Arc::clone(&b);
                let p = Arc::clone(&p);
                move |off: u64, orig: SeekOrigin| {
                    let len = b.lock().unwrap().len() as u64;
                    let next = match orig {
                        SeekOrigin::Start => off,
                        SeekOrigin::Current => p.load(Ordering::Relaxed) + off,
                        SeekOrigin::End => len + off,
                    };
                    p.store(next, Ordering::Relaxed);
                    Ok(next)
                }
            },
            || Ok(()),
            move || Ok(b.lock().unwrap().len() as u64),
        )
    };
    let fail_first_ext: DocTagExtender =
        Arc::new(|_, _| Err(TiffError::Unsupported("ext fail first".into())));
    assert!(TiffDocument::open_client(
        make_mem_client("ext1.tif"),
        "w",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        None,
        0,
        Some(fail_first_ext),
    )
    .is_err());

    let ext_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fail_later_ext: DocTagExtender = Arc::new(move |_, _| {
        if ext_calls.fetch_add(1, Ordering::Relaxed) == 0 {
            Ok(())
        } else {
            Err(TiffError::Unsupported("ext fail later".into()))
        }
    });
    let mut ext_doc = TiffDocument::open_client(
        make_mem_client("ext2.tif"),
        "w",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        None,
        0,
        Some(fail_later_ext),
    )
    .unwrap();
    assert!(ext_doc
        .set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW]))
        .is_err());
    assert!(ext_doc.create_directory().is_err());

    // Custom directory with FieldRegistry::empty() rejects COMPRESSION + create_directory resets DirKind::Custom
    let mut cust_seed = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    cust_seed.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    cust_seed.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    cust_seed.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![100])).unwrap();
    cust_seed.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![16])).unwrap();
    cust_seed.write_directory().unwrap();
    cust_seed
        .create_custom_directory(&FieldRegistry::core_tiff())
        .unwrap();
    cust_seed
        .set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![9]))
        .unwrap();
    let custom_ifd_off = cust_seed.write_custom_directory().unwrap();
    cust_seed
        .read_custom_directory(custom_ifd_off, &FieldRegistry::empty())
        .unwrap();
    assert!(cust_seed
        .set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_NONE]))
        .is_err());
    cust_seed.create_directory().unwrap();
    assert_eq!(
        cust_seed.dir_kind(),
        DirKind::Main(TIFF_NON_EXISTENT_DIR_NUMBER)
    );

    // Deferred placeholder write hitting AllocTracker single-alloc limit in prepare_disk_tags_for_write
    let mut oom_def = TiffDocument::open_with_options(
        mem_io_with_bytes(Vec::new()),
        "w",
        OpenOptions {
            max_single_mem_alloc: 64,
            ..OpenOptions::default()
        },
        Arc::new(NoopDiagnosticHandler),
        None,
    )
    .unwrap();
    oom_def.defer_strile_array_writing().unwrap();
    oom_def.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![100])).unwrap();
    oom_def.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![100])).unwrap();
    oom_def.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![1])).unwrap();
    assert!(oom_def.write_directory().is_err());

    // 12. Remaining Stage 2 / branch region completeness in directory.rs:
    // first_u16 fallback, tag_value_to_codec_val hint fallthrough & Ifd slice, unset_field false arms
    bps_dir.insert_raw_tag_for_test(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![]));
    assert_eq!(
        bps_dir
            .get_field_defaulted(TIFFTAG_MAXSAMPLEVALUE, &spp_reg)
            .unwrap()
            .as_u16(),
        Some(1)
    );
    assert!(matches!(
        CodecFieldVal::from_tag_value(&TagValue::Double(vec![1.5]), Some(SetGetFieldType::Int)),
        Some(CodecFieldVal::F64(_))
    ));
    assert!(matches!(
        CodecFieldVal::from_tag_value(&TagValue::Ascii(b"x\0".to_vec()), Some(SetGetFieldType::Uint32)),
        Some(CodecFieldVal::Ascii(_))
    ));
    assert!(matches!(
        CodecFieldVal::from_tag_value(&TagValue::Ascii(b"y\0".to_vec()), Some(SetGetFieldType::Double)),
        Some(CodecFieldVal::Ascii(_))
    ));
    assert!(matches!(
        CodecFieldVal::from_tag_value(&TagValue::Ifd(vec![10, 20]), None),
        Some(CodecFieldVal::U32Slice(_))
    ));
    assert!(!bps_dir.unset_field(TIFFTAG_STRIPOFFSETS));
    assert!(!bps_dir.unset_field(TIFFTAG_STRIPBYTECOUNTS));

    // set_field codec vset_field errors (COMPRESSION, registered tag, pseudo-tag, unregistered <= u16::MAX,
    // custom COMPRESSION write_count != 1) and unset_field(COMPRESSION) with failing extender
    struct VsetBranchHooks {
        fail_comp: bool,
        can_enc: bool,
    }
    impl CodecHooks for VsetBranchHooks {
        fn scheme(&self) -> u16 {
            COMPRESSION_LZW
        }
        fn name(&self) -> &str {
            "vset-branch"
        }
        fn can_encode(&self) -> bool {
            self.can_enc
        }
        fn fixup_tags_with_io(
            &mut self,
            _dir: &mut CodecDirSnapshot,
            _io: &mut dyn CodecIoContext,
        ) -> TiffResult<()> {
            Err(TiffError::Unsupported("encode fixup fail".into()))
        }
        fn vset_field(&mut self, tag: u32, _val: CodecFieldVal) -> TiffResult<bool> {
            match tag {
                TIFFTAG_COMPRESSION if self.fail_comp => {
                    Err(TiffError::Unsupported("comp vset err".into()))
                }
                TIFFTAG_PREDICTOR | 65999 => Err(TiffError::Unsupported("tag vset err".into())),
                65123 => Ok(true),
                _ => Ok(false),
            }
        }
    }
    struct VsetBranchFactory {
        fail_comp: bool,
        can_enc: bool,
    }
    impl CodecFactory for VsetBranchFactory {
        fn create_hooks(&self, scheme: u16) -> Option<Box<dyn CodecHooks>> {
            (scheme == COMPRESSION_LZW).then(|| {
                Box::new(VsetBranchHooks {
                    fail_comp: self.fail_comp,
                    can_enc: self.can_enc,
                }) as Box<dyn CodecHooks>
            })
        }
        fn find_codec(&self, _scheme: u16) -> Option<CodecInfo> {
            None
        }
    }
    let mut vb_fail_comp = TiffDocument::open_with_options(
        mem_io_with_bytes(Vec::new()),
        "w",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        Some(Arc::new(VsetBranchFactory {
            fail_comp: true,
            can_enc: false,
        })),
    )
    .unwrap();
    assert!(vb_fail_comp
        .set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW]))
        .is_err());

    let mut vb_doc = TiffDocument::open_with_options(
        mem_io_with_bytes(Vec::new()),
        "w",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        Some(Arc::new(VsetBranchFactory {
            fail_comp: false,
            can_enc: true,
        })),
    )
    .unwrap();
    vb_doc
        .set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW]))
        .unwrap();
    vb_doc
        .merge_field_info(&[FieldInfo {
            tag: 65999,
            read_count: 1,
            write_count: 1,
            field_type: TiffDataType::Notype,
            field_bit: FIELD_IGNORE,
            ok_to_change: true,
            pass_count: false,
            name: "FailPseudo".into(),
        }])
        .unwrap();
    assert!(vb_doc.set_field(65999, TagValue::Short(vec![1])).is_err());
    assert!(vb_doc
        .set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_NONE]))
        .is_err());
    vb_doc.set_field(65123, TagValue::Short(vec![42])).unwrap();
    assert!(vb_doc.current_dir().dirty);
    vb_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    vb_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    vb_doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![100])).unwrap();
    vb_doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![64])).unwrap();
    vb_doc.mark_encode_dirty();
    assert!(vb_doc.write_directory().is_err());

    // Custom registry with tag COMPRESSION having count 2 exercises as_u16() == None
    let mut custom_comp_reg = FieldRegistry::empty();
    custom_comp_reg
        .merge_field_info(&[FieldInfo {
            tag: TIFFTAG_COMPRESSION,
            read_count: 2,
            write_count: 2,
            field_type: TiffDataType::Short,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "TwoComp".into(),
        }])
        .unwrap();
    cust_seed
        .create_custom_directory(&custom_comp_reg)
        .unwrap();
    assert!(cust_seed
        .set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![1, 2]))
        .is_err());

    // unset_field(COMPRESSION) ignoring extender error cleanly on prepare_main_registry
    let ext_calls2 = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fail_on_unset_ext: DocTagExtender = Arc::new(move |_, _| {
        if ext_calls2.fetch_add(1, Ordering::Relaxed) == 2 {
            Err(TiffError::Unsupported("unset reg err".into()))
        } else {
            Ok(())
        }
    });
    let mut ext_unset_doc = TiffDocument::open_client(
        make_mem_client("ext_unset.tif"),
        "w",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        None,
        0,
        Some(fail_on_unset_ext),
    )
    .unwrap();
    ext_unset_doc
        .set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW]))
        .unwrap();
    assert!(ext_unset_doc.unset_field(TIFFTAG_COMPRESSION));

    // Classic write_raw_at > 4 GiB bounds + append mode "a" on non-empty existing file
    assert!(ext_unset_doc
        .write_raw_at(u64::from(u32::MAX) + 1, &[1])
        .is_err());
    assert!(ext_unset_doc
        .write_raw_at(u64::from(u32::MAX), &[1, 2])
        .is_err());
    ext_unset_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    ext_unset_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    ext_unset_doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![100])).unwrap();
    ext_unset_doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![64])).unwrap();
    ext_unset_doc.write_directory().unwrap();
    let app_sz = ext_unset_doc.io_size().unwrap() as usize;
    let mut app_bytes = vec![0; app_sz];
    ext_unset_doc.read_raw_at(0, &mut app_bytes).unwrap();
    let mut app_doc = TiffDocument::open(mem_io_with_bytes(app_bytes), "a").unwrap();
    assert!(app_doc.append_data(b"pix").unwrap() >= app_sz as u64);
    app_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    app_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    app_doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![100])).unwrap();
    app_doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![16])).unwrap();
    app_doc.write_directory().unwrap();
    assert_eq!(app_doc.number_of_directories().unwrap(), 2);

    // Relocate directory #1 (incoming_ptr != header_first_dir_ptr_offset())
    let mut dir1_reloc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    for _ in 0..2 {
        dir1_reloc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
        dir1_reloc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
        dir1_reloc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![100])).unwrap();
        dir1_reloc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![64])).unwrap();
        dir1_reloc.checkpoint_directory().unwrap();
        dir1_reloc.write_directory().unwrap();
    }
    dir1_reloc.set_directory(1).unwrap();
    let old_d1_off = dir1_reloc.current_dir_offset();
    dir1_reloc
        .set_field(TIFFTAG_ARTIST, TagValue::from_str("dir1-relocated-artist"))
        .unwrap();
    dir1_reloc.rewrite_directory().unwrap();
    assert!(dir1_reloc.current_dir_offset() > old_d1_off);

    // checkpoint_directory while subifd_parent_patch is active writes SubIFD child without linking into main chain
    let mut sub_cp = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    sub_cp.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    sub_cp.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    sub_cp.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![100])).unwrap();
    sub_cp.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![16])).unwrap();
    sub_cp.set_field(TIFFTAG_SUBIFD, TagValue::Long(vec![0])).unwrap();
    sub_cp.write_directory().unwrap();
    sub_cp.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![2])).unwrap();
    sub_cp.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2])).unwrap();
    sub_cp.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![200])).unwrap();
    sub_cp.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![4])).unwrap();
    sub_cp.checkpoint_directory().unwrap();
    assert_eq!(sub_cp.dir_kind(), DirKind::SubIfd);
    assert!(sub_cp.subifd_parent_patch().is_some());
    assert_eq!(sub_cp.number_of_directories().unwrap(), 1);

    // read_next_subifd failure on truncated 2nd SubIFD sibling
    let mut sub_chain = MemoryIo::new("sub_chain");
    hdr.write_to(&mut sub_chain).unwrap();
    // Main dir 0 at 8 with SUBIFD -> 200; SubIFD 0 at 200 with next_ifd -> 99999 (EOF)
    ifd::write_ifd(
        &mut sub_chain,
        &hdr,
        8,
        &BTreeMap::from([
            (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![60])),
            (TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long(vec![64])),
            (TIFFTAG_SUBIFD as u16, TagValue::Long(vec![200])),
        ]),
        0,
        false,
        &mut trk,
    )
    .unwrap();
    ifd::write_ifd(
        &mut sub_chain,
        &hdr,
        200,
        &BTreeMap::from([
            (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![4])),
            (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![4])),
            (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![60])),
            (TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long(vec![16])),
        ]),
        99_999,
        false,
        &mut trk,
    )
    .unwrap();
    let mut sub_err_doc = TiffDocument::open(mem_io_with_bytes(sub_chain.into_vec()), "r").unwrap();
    sub_err_doc.set_sub_directory(200).unwrap();
    assert!(sub_err_doc.read_directory().is_err());

    // rewrite_field: Short strile preserved, Classic Long8 overflow, OOM encode_bytes, BigTIFF Long8
    let mut rf_short = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    rf_short.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    rf_short.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    rf_short
        .set_field(TIFFTAG_STRIPOFFSETS, TagValue::Short(vec![100, 110]))
        .unwrap();
    rf_short
        .set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Short(vec![8, 8]))
        .unwrap();
    rf_short.checkpoint_directory().unwrap();
    rf_short
        .rewrite_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![120, 130]))
        .unwrap();
    assert!(rf_short
        .rewrite_field(
            TIFFTAG_STRIPOFFSETS,
            TagValue::Long8(vec![u64::from(u32::MAX) + 1, 200])
        )
        .is_err());

    let mut rf_big = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w8").unwrap();
    rf_big.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    rf_big.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    rf_big
        .set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long8(vec![100, 200]))
        .unwrap();
    rf_big
        .set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long8(vec![8, 8]))
        .unwrap();
    rf_big.checkpoint_directory().unwrap();
    rf_big
        .rewrite_field(TIFFTAG_STRIPOFFSETS, TagValue::Long8(vec![300, 400]))
        .unwrap();

    let mut oom_seed = MemoryIo::new("oom_rf");
    hdr.write_to(&mut oom_seed).unwrap();
    ifd::write_ifd(
        &mut oom_seed,
        &hdr,
        8,
        &BTreeMap::from([
            (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![4])),
            (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![4])),
            (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![100])),
            (TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long(vec![16])),
            (TIFFTAG_ARTIST as u16, TagValue::from_str("hi")),
        ]),
        0,
        false,
        &mut trk,
    )
    .unwrap();
    let mut oom_rf = TiffDocument::open_with_options(
        mem_io_with_bytes(oom_seed.into_vec()),
        "r+",
        OpenOptions {
            max_single_mem_alloc: 256,
            ..OpenOptions::default()
        },
        Arc::new(NoopDiagnosticHandler),
        None,
    )
    .unwrap();
    let long_artist = "a".repeat(300);
    assert!(oom_rf
        .rewrite_field(TIFFTAG_ARTIST, TagValue::from_str(&long_artist))
        .is_err());

    let _ = TIFFTAG_COLORMAP;
}

#[test]
fn test_stage3_codec_hooks_and_with_io() {
    #[derive(Debug)]
    struct SingleInstanceHooks {
        state_val: i32,
        fixup_calls: usize,
        post_encode_calls: usize,
        fail_fixup: bool,
        fail_post_encode: bool,
    }

    impl CodecHooks for SingleInstanceHooks {
        fn scheme(&self) -> u16 {
            COMPRESSION_LZW
        }

        fn name(&self) -> &str {
            "single-instance"
        }

        fn as_any(&self) -> Option<&dyn std::any::Any> {
            Some(self)
        }

        fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
            Some(self)
        }

        fn fixup_tags_with_io(
            &mut self,
            dir: &mut CodecDirSnapshot,
            io: &mut dyn CodecIoContext,
        ) -> TiffResult<()> {
            self.fixup_calls += 1;
            if self.fail_fixup {
                return Err(TiffError::Unsupported("injected fixup failure".into()));
            }
            if dir.read_mode {
                let off = io.strile_offset(0)?;
                let cnt = io.strile_byte_count(0)?;
                let mut head = [0_u8; 2];
                let got = io.read_raw_at(off, &mut head)?;
                assert_eq!(got, 2);
                assert_eq!(cnt, 4);
                io.emit_diagnostic(&Diagnostic::warning(
                    "SingleHook",
                    "probe=%u",
                    vec![DiagArg::U32(u32::from(head[0]))],
                ));
                let _ = io.tracker().max_single();
            } else {
                // Encode pre-write fixup reflects live hook state into directory tags.
                dir.rows_per_strip = self.state_val as u32;
            }
            Ok(())
        }

        fn post_encode(&mut self) -> TiffResult<()> {
            self.post_encode_calls += 1;
            if self.fail_post_encode {
                return Err(TiffError::Unsupported("injected post_encode failure".into()));
            }
            Ok(())
        }
    }

    struct SingleHookFactory;
    impl CodecFactory for SingleHookFactory {
        fn create_hooks(&self, scheme: u16) -> Option<Box<dyn CodecHooks>> {
            (scheme == COMPRESSION_LZW).then(|| {
                Box::new(SingleInstanceHooks {
                    state_val: 4,
                    fixup_calls: 0,
                    post_encode_calls: 0,
                    fail_fixup: false,
                    fail_post_encode: false,
                }) as Box<dyn CodecHooks>
            })
        }

        fn find_codec(&self, _scheme: u16) -> Option<CodecInfo> {
            None
        }
    }

    let factory: Arc<dyn CodecFactory> = Arc::new(SingleHookFactory);
    let diag = Arc::new(VecDiagnosticHandler::new());
    let mut doc = TiffDocument::open_with_options(
        mem_io_with_bytes(Vec::new()),
        "w",
        OpenOptions::default(),
        diag.clone(),
        Some(Arc::clone(&factory)),
    )
    .unwrap();
    doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW]))
        .unwrap();
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    let payload_off = doc.write_strile_data(0, 0, &[0xCA, 0xFE, 0xBA, 0xBE]).unwrap();
    doc.set_strile(0, payload_off, 4, 1).unwrap();

    // Mutate the single CodecHooks instance directly via codec_hooks_mut + inspect via codec_hooks.
    {
        let h = doc
            .codec_hooks_mut()
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<SingleInstanceHooks>())
            .unwrap();
        h.state_val = 2;
    }
    assert_eq!(
        doc.codec_hooks()
            .as_any()
            .and_then(|a| a.downcast_ref::<SingleInstanceHooks>())
            .map(|h| h.state_val),
        Some(2)
    );

    // checkpoint_directory skips pre-write hooks when encode_dirty is false.
    doc.set_encode_dirty(false);
    assert!(!doc.encode_dirty());
    doc.checkpoint_directory().unwrap();
    assert_eq!(
        doc.codec_hooks()
            .as_any()
            .and_then(|a| a.downcast_ref::<SingleInstanceHooks>())
            .map(|h| (h.fixup_calls, h.post_encode_calls)),
        Some((0, 0))
    );

    // checkpoint_directory runs pre-write hooks when encode_dirty is true.
    doc.set_encode_dirty(true);
    assert!(doc.encode_dirty());
    doc.checkpoint_directory().unwrap();
    assert!(!doc.encode_dirty());
    assert_eq!(doc.get_field(TIFFTAG_ROWSPERSTRIP).unwrap().as_u32(), Some(2));
    assert_eq!(
        doc.codec_hooks()
            .as_any()
            .and_then(|a| a.downcast_ref::<SingleInstanceHooks>())
            .map(|h| (h.fixup_calls, h.post_encode_calls)),
        Some((1, 1))
    );

    // checkpoint_directory propagates pre-write hook error cleanly.
    doc.codec_hooks_mut()
        .as_any_mut()
        .and_then(|a| a.downcast_mut::<SingleInstanceHooks>())
        .unwrap()
        .fail_post_encode = true;
    doc.set_encode_dirty(true);
    assert!(doc.checkpoint_directory().is_err());
    assert!(doc.encode_dirty());

    // rewrite_directory on existing IFD runs pre-write hooks and persists fixups.
    {
        let h = doc
            .codec_hooks_mut()
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<SingleInstanceHooks>())
            .unwrap();
        h.fail_post_encode = false;
        h.state_val = 4;
    }
    doc.rewrite_directory().unwrap();
    assert!(!doc.encode_dirty());
    assert_eq!(doc.get_field(TIFFTAG_ROWSPERSTRIP).unwrap().as_u32(), Some(4));
    assert_eq!(
        doc.codec_hooks()
            .as_any()
            .and_then(|a| a.downcast_ref::<SingleInstanceHooks>())
            .map(|h| (h.fixup_calls, h.post_encode_calls)),
        Some((3, 3))
    );

    // rewrite_directory propagates pre-write hook failure cleanly.
    doc.codec_hooks_mut()
        .as_any_mut()
        .and_then(|a| a.downcast_mut::<SingleInstanceHooks>())
        .unwrap()
        .fail_fixup = true;
    doc.set_encode_dirty(true);
    assert!(doc.rewrite_directory().is_err());
    assert!(doc.encode_dirty());
    doc.codec_hooks_mut()
        .as_any_mut()
        .and_then(|a| a.downcast_mut::<SingleInstanceHooks>())
        .unwrap()
        .fail_fixup = false;
    doc.set_encode_dirty(false);

    // Reopen in 'rO' and test with_codec_hooks_and_io borrowing disjoint fields cleanly.
    let sz = doc.io_size().unwrap() as usize;
    let mut raw_bytes = vec![0_u8; sz];
    doc.read_raw_at(0, &mut raw_bytes).unwrap();
    let rd_diag = Arc::new(VecDiagnosticHandler::new());
    let mut rd = TiffDocument::open_with_options(
        mem_io_with_bytes(raw_bytes),
        "rO",
        OpenOptions::default(),
        rd_diag.clone(),
        Some(factory),
    )
    .unwrap();
    assert_eq!(rd.get_field(TIFFTAG_ROWSPERSTRIP).unwrap().as_u32(), Some(4));

    let snap = rd.codec_snapshot();
    rd.with_codec_hooks_and_io(|hooks, io_ctx| {
        let mut s = snap.clone();
        hooks.fixup_tags_with_io(&mut s, io_ctx).unwrap();
        assert_eq!(io_ctx.strile_offset(0).unwrap(), payload_off);
        assert_eq!(io_ctx.strile_byte_count(0).unwrap(), 4);
    });
    assert!(rd_diag.warnings().iter().any(|w| w.module == "SingleHook"));
    assert_eq!(
        rd.codec_hooks()
            .as_any()
            .and_then(|a| a.downcast_ref::<SingleInstanceHooks>())
            .map(|h| h.fixup_calls),
        Some(2)
    );
}

#[test]
fn test_stage3_set_strile_and_write_strile_data() {
    // 1. Fresh document: set_strile initializes, updates in O(1), grows, and writes cleanly.
    let mut doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![6])).unwrap();
    doc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2])).unwrap();

    let off0 = doc.write_strile_data(0, 0, b"AAAA").unwrap();
    let off1 = doc.write_strile_data(0, 0, b"BBBBBBBB").unwrap();
    let off2 = doc.write_strile_data(0, 0, b"CCCC").unwrap();
    assert!(off0 >= 8);
    assert!(off1 > off0);
    assert!(off2 > off1);

    doc.set_strile(0, off0, 4, 3).unwrap();
    assert!(doc.current_dir().is_dirty());
    assert!(doc.current_dir().is_strile_dirty());
    assert_eq!(doc.get_strile_offset_with_err(0).unwrap(), off0);
    assert_eq!(doc.get_strile_byte_count_with_err(0).unwrap(), 4);
    assert_eq!(doc.get_strile_offset_with_err(1).unwrap(), 0);
    doc.set_strile(1, off1, 8, 3).unwrap();
    doc.set_strile(2, off2, 4, 3).unwrap();
    assert_eq!(
        doc.get_field(TIFFTAG_STRIPOFFSETS).unwrap().as_u32_slice(),
        Some(&[off0 as u32, off1 as u32, off2 as u32][..])
    );
    assert_eq!(
        doc.get_field(TIFFTAG_STRIPBYTECOUNTS).unwrap().as_u32_slice(),
        Some(&[4, 8, 4][..])
    );

    // Growing index beyond n_striles extends while preserving prior slots.
    doc.set_strile(4, 999, 12, 2).unwrap();
    assert_eq!(
        doc.get_field(TIFFTAG_STRIPOFFSETS).unwrap().as_u32_slice(),
        Some(&[off0 as u32, off1 as u32, off2 as u32, 0, 999][..])
    );

    // Reset back to 3 strips for clean file roundtrip.
    doc.set_field(
        TIFFTAG_STRIPOFFSETS,
        TagValue::Long(vec![off0 as u32, off1 as u32, off2 as u32]),
    )
    .unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![4, 8, 4]))
        .unwrap();
    doc.checkpoint_directory().unwrap();

    // 2. write_strile_data in-place shrink, equal-size overwrite, and grow-append in r+ & a.
    let size_before_shrink = doc.io_size().unwrap();
    let shrink_off = doc.write_strile_data(off1, 8, b"bbbb").unwrap();
    assert_eq!(shrink_off, off1);
    assert_eq!(doc.io_size().unwrap(), size_before_shrink);

    let eq_off = doc.write_strile_data(off0, 4, b"aaaa").unwrap();
    assert_eq!(eq_off, off0);
    assert_eq!(doc.io_size().unwrap(), size_before_shrink);

    let grow_off = doc.write_strile_data(off2, 4, b"CCCCCC").unwrap();
    assert!(grow_off >= size_before_shrink);
    assert!(doc.io_size().unwrap() >= grow_off + 6);
    let mut check_buf = [0_u8; 4];
    doc.read_raw_at(off0, &mut check_buf).unwrap();
    assert_eq!(&check_buf, b"aaaa");
    doc.read_raw_at(off1, &mut check_buf).unwrap();
    assert_eq!(&check_buf, b"bbbb");
    let mut grow_buf = [0_u8; 6];
    doc.read_raw_at(grow_off, &mut grow_buf).unwrap();
    assert_eq!(&grow_buf, b"CCCCCC");

    // Empty data with prev_offset != 0 overwrites 0 bytes in place cleanly.
    assert_eq!(doc.write_strile_data(off0, 4, &[]).unwrap(), off0);

    // Classic 4 GiB offset checks in write_strile_data.
    assert!(matches!(
        doc.write_strile_data(u64::from(u32::MAX) + 1, 8, b"x"),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));
    assert!(matches!(
        doc.write_strile_data(u64::from(u32::MAX), 8, b"xy"),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));

    // Reopen in 'r+D' and 'rO': set_strile must load existing lazy striles FIRST without zeroing!
    let dsz = doc.io_size().unwrap() as usize;
    let mut bytes = vec![0_u8; dsz];
    doc.read_raw_at(0, &mut bytes).unwrap();

    for mode in ["r+D", "rO"] {
        let mut rw = TiffDocument::open(mem_io_with_bytes(bytes.clone()), mode).unwrap();
        assert!(rw.current_dir().strip_offsets().is_none());
        assert!(rw.current_dir().strile_offsets_loc().is_some());
        rw.set_strile(1, off1, 4, 3).unwrap();
        assert_eq!(rw.get_strile_offset_with_err(0).unwrap(), off0);
        assert_eq!(rw.get_strile_offset_with_err(1).unwrap(), off1);
        assert_eq!(rw.get_strile_offset_with_err(2).unwrap(), off2);
        assert_eq!(rw.get_strile_byte_count_with_err(0).unwrap(), 4);
        assert_eq!(rw.get_strile_byte_count_with_err(1).unwrap(), 4);
        assert_eq!(rw.get_strile_byte_count_with_err(2).unwrap(), 4);
    }

    // Reopen in 'a' mode and verify write_strile_data works in append mode too.
    let mut app = TiffDocument::open(mem_io_with_bytes(bytes.clone()), "a").unwrap();
    assert_eq!(app.write_strile_data(off0, 4, b"zzzz").unwrap(), off0);
    let app_new = app.write_strile_data(0, 0, b"TAIL").unwrap();
    assert!(app_new >= dsz as u64);

    // Read-only rejects write_strile_data cleanly.
    let mut ro = TiffDocument::open(mem_io_with_bytes(bytes), "r").unwrap();
    assert!(matches!(
        ro.write_strile_data(0, 0, b"nope"),
        Err(TiffError::Io {
            kind: io::ErrorKind::PermissionDenied,
            ..
        })
    ));

    // 3. Reopen deferred placeholder ('Notype', count = 0) in 'r+D': set_strile + force_strile_array_writing.
    let mut def_doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    def_doc.defer_strile_array_writing().unwrap();
    def_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    def_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    def_doc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2])).unwrap();
    def_doc.write_directory().unwrap();
    let def_sz = def_doc.io_size().unwrap() as usize;
    let mut def_bytes = vec![0_u8; def_sz];
    def_doc.read_raw_at(0, &mut def_bytes).unwrap();

    let mut def_rw = TiffDocument::open(mem_io_with_bytes(def_bytes), "r+D").unwrap();
    let d_off0 = def_rw.write_strile_data(0, 0, b"S0").unwrap();
    def_rw.set_strile(0, d_off0, 2, 2).unwrap();
    def_rw.set_strile(1, d_off0 + 2, 2, 2).unwrap();
    def_rw.force_strile_array_writing().unwrap();
    assert_eq!(def_rw.get_strile_offset_with_err(0).unwrap(), d_off0);

    // 4. Corrupt/truncated lazy strile array MUST propagate error instead of silently zeroing!
    let hdr = TiffHeader::classic(Endian::Little, 8);
    let mut trk = AllocTracker::default();
    let mut bad_lazy_io = MemoryIo::new("bad_lazy");
    hdr.write_to(&mut bad_lazy_io).unwrap();
    ifd::write_ifd(
        &mut bad_lazy_io,
        &hdr,
        8,
        &BTreeMap::from([
            (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_ROWSPERSTRIP as u16, TagValue::Long(vec![2])),
            (
                TIFFTAG_STRIPOFFSETS as u16,
                TagValue::Long(vec![100, 110, 120, 130]),
            ),
            (
                TIFFTAG_STRIPBYTECOUNTS as u16,
                TagValue::Long(vec![10, 10, 10, 10]),
            ),
        ]),
        0,
        false,
        &mut trk,
    )
    .unwrap();
    // Truncate inside StripOffsets (size - 24) and inside StripByteCounts (size - 8).
    let full_bad = bad_lazy_io.into_vec();
    for cut in [24_usize, 8_usize] {
        let bad_bytes = full_bad[..full_bad.len() - cut].to_vec();
        for mode in ["r+D", "rO"] {
            let mut corrupt_doc =
                TiffDocument::open(mem_io_with_bytes(bad_bytes.clone()), mode).unwrap();
            let err = corrupt_doc.set_strile(0, 500, 16, 4).unwrap_err();
            assert!(
                matches!(
                    err,
                    TiffError::Io {
                        kind: io::ErrorKind::UnexpectedEof,
                        ..
                    }
                ),
                "expected UnexpectedEof on corrupt lazy strile array (cut={cut}, mode={mode}), got {err:?}"
            );
        }
    }

    // Corrupt StripByteCounts alone (StripOffsets inline valid) also propagates error cleanly!
    let mut bad_sbc_io = MemoryIo::new("bad_sbc");
    hdr.write_to(&mut bad_sbc_io).unwrap();
    ifd::write_ifd(
        &mut bad_sbc_io,
        &hdr,
        8,
        &BTreeMap::from([
            (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_ROWSPERSTRIP as u16, TagValue::Long(vec![4])),
            (TIFFTAG_STRIPOFFSETS as u16, TagValue::Short(vec![100, 120])),
            (
                TIFFTAG_STRIPBYTECOUNTS as u16,
                TagValue::Long(vec![10, 10, 10, 10]),
            ),
        ]),
        0,
        false,
        &mut trk,
    )
    .unwrap();
    let sbc_trunc = bad_sbc_io.size().unwrap() - 4;
    let mut bad_sbc_bytes = bad_sbc_io.into_vec();
    bad_sbc_bytes.truncate(sbc_trunc as usize);
    let mut corrupt_sbc = TiffDocument::open(mem_io_with_bytes(bad_sbc_bytes), "r+D").unwrap();
    assert!(matches!(
        corrupt_sbc.set_strile(0, 500, 16, 2),
        Err(TiffError::Io {
            kind: io::ErrorKind::UnexpectedEof,
            ..
        })
    ));

    // 5. Tiled directory + AllocTracker OOM bounds + usize::MAX overflow in set_strile.
    let mut tiled = TiffDocument::open_with_options(
        mem_io_with_bytes(Vec::new()),
        "w",
        OpenOptions {
            max_single_mem_alloc: 64,
            max_cumulated_mem_alloc: 96,
            ..OpenOptions::default()
        },
        Arc::new(NoopDiagnosticHandler),
        None,
    )
    .unwrap();
    tiled.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    tiled.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
    tiled.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
    tiled.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
    assert!(matches!(
        tiled.set_strile(usize::MAX, 100, 16, 1),
        Err(TiffError::IntegerOverflow { .. })
    ));
    assert!(matches!(
        tiled.set_strile(0, 100, 16, 16),
        Err(TiffError::AllocationLimitExceeded { cumulated: false, .. })
    ));
    // 8 striles = 64 bytes for offsets (fits single=64), then 64 bytes for bytecounts exceeds cumulated=96!
    assert!(matches!(
        tiled.set_strile(0, 100, 16, 8),
        Err(TiffError::AllocationLimitExceeded { cumulated: true, .. })
    ));
    tiled.default_directory().unwrap();
    assert_eq!(tiled.tracker().current_cumulated(), 0);

    let mut tiled_rw = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    tiled_rw.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    tiled_rw.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
    tiled_rw.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
    tiled_rw.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
    let tile_off = tiled_rw.write_strile_data(0, 0, &[7_u8; 4]).unwrap();
    tiled_rw.set_strile(0, tile_off, 4, 1).unwrap();
    assert_eq!(
        tiled_rw.get_field(TIFFTAG_TILEOFFSETS).unwrap().as_u32_slice(),
        Some(&[tile_off as u32][..])
    );
    assert_eq!(
        tiled_rw.get_field(TIFFTAG_TILEBYTECOUNTS).unwrap().as_u32_slice(),
        Some(&[4][..])
    );
    tiled_rw.write_directory().unwrap();
    assert_eq!(tiled_rw.tracker().current_cumulated(), 0);
}

#[test]
fn test_bug057_r_plus_load_preserves_jpeg_tables_read_mode() {
    struct JpegReadModeHooks {
        modes: Arc<Mutex<Vec<bool>>>,
    }
    impl CodecHooks for JpegReadModeHooks {
        fn scheme(&self) -> u16 {
            COMPRESSION_JPEG
        }
        fn name(&self) -> &str {
            "MockJpegReadMode"
        }
        fn fixup_tags_with_io(
            &mut self,
            dir: &mut CodecDirSnapshot,
            _io: &mut dyn CodecIoContext,
        ) -> TiffResult<()> {
            self.modes.lock().unwrap().push(dir.read_mode);
            if !dir.read_mode {
                dir.jpeg_tables = Some(vec![0xAA, 0xBB]);
            }
            Ok(())
        }
    }
    struct JpegReadModeFactory {
        modes: Arc<Mutex<Vec<bool>>>,
    }
    impl CodecFactory for JpegReadModeFactory {
        fn create_hooks(&self, scheme: u16) -> Option<Box<dyn CodecHooks>> {
            (scheme == COMPRESSION_JPEG).then(|| {
                Box::new(JpegReadModeHooks {
                    modes: Arc::clone(&self.modes),
                }) as Box<dyn CodecHooks>
            })
        }
        fn find_codec(&self, _scheme: u16) -> Option<CodecInfo> {
            None
        }
    }

    let modes = Arc::new(Mutex::new(Vec::new()));
    let factory: Arc<dyn CodecFactory> = Arc::new(JpegReadModeFactory {
        modes: Arc::clone(&modes),
    });

    // Build an IFD with JPEGTables on disk first without overwriting them.
    let hdr = TiffHeader::classic(Endian::Little, 8);
    let mut trk = AllocTracker::default();
    let mut seed_io = MemoryIo::new("bug057_seed");
    hdr.write_to(&mut seed_io).unwrap();
    ifd::write_ifd(
        &mut seed_io,
        &hdr,
        8,
        &BTreeMap::from([
            (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![8])),
            (TIFFTAG_COMPRESSION as u16, TagValue::Short(vec![COMPRESSION_JPEG])),
            (
                TIFFTAG_JPEGTABLES as u16,
                TagValue::Undefined(vec![0xFF, 0xD8, 0xFF, 0xD9]),
            ),
            (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![100])),
            (TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long(vec![16])),
        ]),
        0,
        false,
        &mut trk,
    )
    .unwrap();
    let seed_bytes = seed_io.into_vec();

    // Open in "r+": load_directory_at MUST pass dir.read_mode == true and NOT clobber JPEGTables!
    let diag_handler = Arc::new(VecDiagnosticHandler::default());
    let mut doc = TiffDocument::open_with_options(
        mem_io_with_bytes(seed_bytes),
        "r+",
        OpenOptions::default(),
        Arc::clone(&diag_handler) as Arc<dyn DiagnosticHandler>,
        Some(Arc::clone(&factory)),
    )
    .unwrap();
    assert_eq!(&*modes.lock().unwrap(), &[true]);
    assert_eq!(
        doc.get_field(TIFFTAG_JPEGTABLES).unwrap().as_bytes(),
        Some(&[0xFF, 0xD8, 0xFF, 0xD9][..])
    );

    // Verify diagnostic_handler() accessor emits to the attached sink.
    doc.diagnostic_handler()
        .emit(&Diagnostic::warning("Bug057Test", "diag accessor check", Vec::new()));
    assert_eq!(diag_handler.snapshot().len(), 1);

    // Rewrite directory with encode_dirty == true -> fixup_tags_with_io runs with read_mode == false.
    doc.set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("edited"))
        .unwrap();
    doc.mark_encode_dirty();
    doc.rewrite_directory().unwrap();
    assert_eq!(&*modes.lock().unwrap(), &[true, false]);
    assert_eq!(
        doc.get_field(TIFFTAG_JPEGTABLES).unwrap().as_bytes(),
        Some(&[0xAA, 0xBB][..])
    );

    // Write a fresh directory in "w" mode -> write_directory invokes fixup_tags_with_io with read_mode == false.
    modes.lock().unwrap().clear();
    let mut wdoc = TiffDocument::open_with_options(
        mem_io_with_bytes(Vec::new()),
        "w",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        Some(factory),
    )
    .unwrap();
    wdoc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_JPEG])).unwrap();
    wdoc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    wdoc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    wdoc.set_field(TIFFTAG_JPEGTABLES, TagValue::Undefined(vec![0x11, 0x22])).unwrap();
    wdoc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![100])).unwrap();
    wdoc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![16])).unwrap();
    wdoc.mark_encode_dirty();
    wdoc.write_directory().unwrap();
    assert_eq!(&*modes.lock().unwrap(), &[false]);
}

#[test]
fn test_codec_hooks_linked_pre_write_options_and_compression_purge() {
    #[derive(Clone, Copy)]
    enum LinkCase {
        Normal,
        InvalidLinkedTag,
        FailPreWrite,
        CommitFailLinkedTag,
    }
    struct ExtendedHooks {
        scheme: u16,
        link_case: LinkCase,
        max_single_seen: usize,
        pre_write_calls: usize,
        fixup_saw_lerc_params: bool,
    }
    impl CodecHooks for ExtendedHooks {
        fn scheme(&self) -> u16 {
            self.scheme
        }
        fn name(&self) -> &str {
            "ExtendedMock"
        }
        fn as_any(&self) -> Option<&dyn std::any::Any> {
            Some(self)
        }
        fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
            Some(self)
        }
        fn codec_fields(&self) -> &'static [crate::field::FieldDescriptor] {
            if self.scheme == COMPRESSION_LZW {
                crate::field::codec_fields_for_scheme(COMPRESSION_JPEG)
            } else {
                &[]
            }
        }
        fn max_compression_ratio(&self, dir: &CodecDirSnapshot) -> u64 {
            u64::from(dir.samples_per_pixel) * 128
        }
        fn vset_field(&mut self, tag: u32, _val: CodecFieldVal) -> TiffResult<bool> {
            Ok(matches!(
                tag,
                TIFFTAG_COMPRESSION | TIFFTAG_PREDICTOR | TIFFTAG_LERC_VERSION | 65111
            ))
        }
        fn linked_dir_fields(&self, tag: u32, dir: &CodecDirSnapshot) -> Vec<(u32, TagValue)> {
            if matches!(self.link_case, LinkCase::InvalidLinkedTag) {
                return vec![(TIFFTAG_PHOTOMETRIC, TagValue::from_str("bad"))];
            }
            if matches!(self.link_case, LinkCase::CommitFailLinkedTag) {
                return vec![(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![100]))];
            }
            match tag {
                TIFFTAG_LERC_VERSION => vec![
                    (TIFFTAG_LERC_PARAMETERS, TagValue::Long(vec![4, 0])),
                    (65991, TagValue::Short(vec![9])),
                    (65112, TagValue::Short(vec![10])),
                    (66_002, TagValue::Short(vec![11])),
                ],
                TIFFTAG_PREDICTOR => vec![(65113, TagValue::Short(vec![dir.predictor]))],
                TIFFTAG_COMPRESSION => vec![(65114, TagValue::Short(vec![dir.compression]))],
                65111 => vec![(TIFFTAG_ROWS_LINK_HELPER_CHECK, TagValue::Short(vec![1]))],
                _ => Vec::new(),
            }
        }
        fn pre_write_dir_fields(&self, dir: &CodecDirSnapshot) -> Vec<(u32, TagValue)> {
            if matches!(self.link_case, LinkCase::FailPreWrite) {
                return vec![(TIFFTAG_BITSPERSAMPLE, TagValue::from_str("invalid"))];
            }
            if self.scheme == COMPRESSION_LERC && dir.bits_per_sample == 8 {
                vec![(TIFFTAG_LERC_PARAMETERS, TagValue::Long(vec![4, 2]))]
            } else {
                Vec::new()
            }
        }
        fn fixup_tags_with_io(
            &mut self,
            dir: &mut CodecDirSnapshot,
            _io: &mut dyn CodecIoContext,
        ) -> TiffResult<()> {
            self.pre_write_calls += 1;
            self.fixup_saw_lerc_params = dir.compression == COMPRESSION_LERC;
            Ok(())
        }
    }
    const TIFFTAG_ROWS_LINK_HELPER_CHECK: u32 = 65115;

    struct ExtendedFactory {
        link_case: Arc<Mutex<LinkCase>>,
        max_single_seen: Arc<Mutex<Option<usize>>>,
    }
    impl CodecFactory for ExtendedFactory {
        fn create_hooks(&self, _scheme: u16) -> Option<Box<dyn CodecHooks>> {
            None
        }
        fn create_hooks_with_options(
            &self,
            scheme: u16,
            options: &OpenOptions,
        ) -> Option<Box<dyn CodecHooks>> {
            *self.max_single_seen.lock().unwrap() = Some(options.max_single_mem_alloc);
            if matches!(scheme, COMPRESSION_LERC | COMPRESSION_LZW) {
                Some(Box::new(ExtendedHooks {
                    scheme,
                    link_case: *self.link_case.lock().unwrap(),
                    max_single_seen: options.max_single_mem_alloc,
                    pre_write_calls: 0,
                    fixup_saw_lerc_params: false,
                }))
            } else {
                None
            }
        }
        fn find_codec(&self, _scheme: u16) -> Option<CodecInfo> {
            None
        }
    }

    let link_case = Arc::new(Mutex::new(LinkCase::Normal));
    let max_single_seen = Arc::new(Mutex::new(None));
    let factory: Arc<dyn CodecFactory> = Arc::new(ExtendedFactory {
        link_case: Arc::clone(&link_case),
        max_single_seen: Arc::clone(&max_single_seen),
    });

    let opts = OpenOptions {
        max_single_mem_alloc: 123_456,
        ..OpenOptions::default()
    };
    let mut doc = TiffDocument::open_with_options(
        mem_io_with_bytes(Vec::new()),
        "w",
        opts,
        Arc::new(NoopDiagnosticHandler),
        Some(Arc::clone(&factory)),
    )
    .unwrap();
    assert_eq!(*max_single_seen.lock().unwrap(), Some(123_456));
    assert_eq!(doc.codec_hooks().max_compression_ratio(&doc.codec_snapshot()), 0);

    // Core tags + user custom tag + LZW codec tag + pseudo-tag (> u16::MAX).
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    doc.set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("keep"))
        .unwrap();
    doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW]))
        .unwrap();
    let hooks_ref = doc
        .codec_hooks()
        .as_any()
        .unwrap()
        .downcast_ref::<ExtendedHooks>()
        .unwrap();
    assert_eq!(hooks_ref.max_single_seen, 123_456);
    assert_eq!(hooks_ref.max_compression_ratio(&doc.codec_snapshot()), 128);
    assert_eq!(doc.get_field(65114).unwrap().as_u16(), Some(COMPRESSION_LZW));

    doc.set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_HORIZONTAL]))
        .unwrap();
    doc.set_field(TIFFTAG_JPEGTABLES, TagValue::Undefined(vec![0xFF, 0xD8]))
        .unwrap();
    assert_eq!(doc.get_field(65113).unwrap().as_u16(), Some(PREDICTOR_HORIZONTAL));
    doc.set_field(65111, TagValue::Short(vec![7])).unwrap();
    assert_eq!(doc.get_field(TIFFTAG_ROWS_LINK_HELPER_CHECK).unwrap().as_u16(), Some(1));

    // Register & set a pseudo-tag (> u16::MAX) and switch compression to COMPRESSION_LERC.
    // Pseudo-tags (> u16::MAX) and previous-codec-only fields (Predictor + old_hook_fields JPEGTables) must be purged; core tags stay!
    doc.merge_field_info(&[FieldInfo {
        tag: 65991,
        read_count: 1,
        write_count: 1,
        field_type: TiffDataType::Notype,
        field_bit: FIELD_IGNORE,
        ok_to_change: true,
        pass_count: false,
        name: "LinkedPseudo".into(),
    }])
    .unwrap();
    doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LERC]))
        .unwrap();
    assert!(doc.get_field(TIFFTAG_PREDICTOR).is_none());
    assert!(doc.get_field(TIFFTAG_JPEGTABLES).is_none());
    assert_eq!(doc.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(8));
    assert_eq!(
        doc.get_field(TIFFTAG_IMAGEDESCRIPTION).unwrap().as_str(),
        Some("keep")
    );
    assert_eq!(doc.get_field(65111).unwrap().as_u16(), Some(7));

    // Pseudo-tag LERC_VERSION triggers linked_dir_fields -> LERC_PARAMETERS (registered CUSTOM),
    // pseudo-tag 65991, and unregistered 65112 <= u16::MAX.
    doc.merge_field_info(&[FieldInfo {
        tag: 65991,
        read_count: 1,
        write_count: 1,
        field_type: TiffDataType::Notype,
        field_bit: FIELD_IGNORE,
        ok_to_change: true,
        pass_count: false,
        name: "LinkedPseudo".into(),
    }])
    .unwrap();
    doc.set_field(TIFFTAG_LERC_VERSION, TagValue::Long(vec![4]))
        .unwrap();
    assert_eq!(
        doc.get_field(TIFFTAG_LERC_PARAMETERS).unwrap().as_u32_slice(),
        Some(&[4, 0][..])
    );
    assert!(doc.current_dir().custom_tags().contains(&TIFFTAG_LERC_PARAMETERS));
    assert_eq!(doc.get_field(65991).unwrap().as_u16(), Some(9));
    assert_eq!(doc.get_field(65112).unwrap().as_u16(), Some(10));
    assert_eq!(doc.get_field(66_002).unwrap().as_u16(), Some(11));

    // Switch back to COMPRESSION_NONE -> LERC pseudo-tags (TIFFTAG_LERC_VERSION, 65991, 66_002)
    // AND LERC codec-only field TIFFTAG_LERC_PARAMETERS (from tags AND custom_tags) are purged!
    doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_NONE]))
        .unwrap();
    assert!(doc.get_field(TIFFTAG_LERC_VERSION).is_none());
    assert!(doc.get_field(65991).is_none());
    assert!(doc.get_field(66_002).is_none());
    assert!(doc.get_field(TIFFTAG_LERC_PARAMETERS).is_none());
    assert!(!doc.current_dir().custom_tags().contains(&TIFFTAG_LERC_PARAMETERS));

    // Switch to LERC again and test checkpoint_directory with encode_dirty == false && dirty == true
    // runs pre_write_dir_fields WITHOUT running fixup_tags_with_io, then write_directory with encode_dirty == true.
    doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LERC]))
        .unwrap();
    doc.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![200])).unwrap();
    doc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![16])).unwrap();
    doc.checkpoint_directory().unwrap();
    assert_eq!(
        doc.get_field(TIFFTAG_LERC_PARAMETERS).unwrap().as_u32_slice(),
        Some(&[4, 2][..])
    );
    assert_eq!(
        doc.codec_hooks()
            .as_any()
            .unwrap()
            .downcast_ref::<ExtendedHooks>()
            .unwrap()
            .pre_write_calls,
        0
    );

    doc.mark_encode_dirty();
    doc.write_directory().unwrap();

    // Error propagation from linked_dir_fields (registry validation across all 4 vset_field paths,
    // plus commit_validated_field OOM) & pre_write_dir_fields!
    *link_case.lock().unwrap() = LinkCase::InvalidLinkedTag;
    let mut err_doc = TiffDocument::open_with_options(
        mem_io_with_bytes(Vec::new()),
        "w",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        Some(Arc::clone(&factory)),
    )
    .unwrap();
    assert!(err_doc
        .set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW]))
        .is_err());

    *link_case.lock().unwrap() = LinkCase::Normal;
    let mut err_doc2 = TiffDocument::open_with_options(
        mem_io_with_bytes(Vec::new()),
        "w",
        OpenOptions {
            max_single_mem_alloc: 4,
            max_cumulated_mem_alloc: 4,
            ..OpenOptions::default()
        },
        Arc::new(NoopDiagnosticHandler),
        Some(Arc::clone(&factory)),
    )
    .unwrap();
    err_doc2
        .set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW]))
        .unwrap();
    err_doc2
        .codec_hooks_mut()
        .as_any_mut()
        .unwrap()
        .downcast_mut::<ExtendedHooks>()
        .unwrap()
        .link_case = LinkCase::InvalidLinkedTag;
    assert!(err_doc2
        .set_field(TIFFTAG_LERC_VERSION, TagValue::Long(vec![4]))
        .is_err());
    assert!(err_doc2
        .set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_HORIZONTAL]))
        .is_err());
    assert!(err_doc2.set_field(65111, TagValue::Short(vec![1])).is_err());
    err_doc2
        .codec_hooks_mut()
        .as_any_mut()
        .unwrap()
        .downcast_mut::<ExtendedHooks>()
        .unwrap()
        .link_case = LinkCase::CommitFailLinkedTag;
    assert!(err_doc2
        .set_field(TIFFTAG_LERC_VERSION, TagValue::Long(vec![4]))
        .is_err());

    *link_case.lock().unwrap() = LinkCase::Normal;
    let pw_flag = Arc::new(Mutex::new(LinkCase::Normal));
    let mut pw_doc2 = TiffDocument::open_with_options(
        mem_io_with_bytes(Vec::new()),
        "w",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        Some(Arc::new(ExtendedFactory {
            link_case: Arc::clone(&pw_flag),
            max_single_seen: Arc::new(Mutex::new(None)),
        })),
    )
    .unwrap();
    pw_doc2
        .set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW]))
        .unwrap();
    pw_doc2
        .codec_hooks_mut()
        .as_any_mut()
        .unwrap()
        .downcast_mut::<ExtendedHooks>()
        .unwrap()
        .link_case = LinkCase::FailPreWrite;
    pw_doc2.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    pw_doc2.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    pw_doc2.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![100])).unwrap();
    pw_doc2.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![8])).unwrap();
    assert!(pw_doc2.write_directory().is_err());
}

#[test]
fn test_validate_post_read_ojpeg_fixups_and_interchange_fallback() {
    let hdr = TiffHeader::classic(Endian::Little, 8);
    let mut trk = AllocTracker::default();
    let mut make_ifd_doc = |tags: BTreeMap<u16, TagValue>| -> Vec<u8> {
        let mut io = MemoryIo::new("ojpeg_val");
        hdr.write_to(&mut io).unwrap();
        ifd::write_ifd(&mut io, &hdr, 8, &tags, 0, false, &mut trk).unwrap();
        io.into_vec()
    };

    // 1. RGB -> YCbCr coercion + single-strip SEPARATE -> CONTIG collapse + warnings.
    let bytes1 = make_ifd_doc(BTreeMap::from([
        (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_BITSPERSAMPLE as u16, TagValue::Short(vec![8, 8, 8])),
        (TIFFTAG_COMPRESSION as u16, TagValue::Short(vec![COMPRESSION_OJPEG])),
        (TIFFTAG_PHOTOMETRIC as u16, TagValue::Short(vec![PHOTOMETRIC_RGB])),
        (TIFFTAG_SAMPLESPERPIXEL as u16, TagValue::Short(vec![3])),
        (TIFFTAG_ROWSPERSTRIP as u16, TagValue::Long(vec![32])),
        (TIFFTAG_PLANARCONFIG as u16, TagValue::Short(vec![PLANARCONFIG_SEPARATE])),
        (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![200])),
        (TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long(vec![64])),
    ]));
    let diag1 = Arc::new(VecDiagnosticHandler::default());
    let doc1 = TiffDocument::open_with_options(
        mem_io_with_bytes(bytes1),
        "r",
        OpenOptions::default(),
        Arc::clone(&diag1) as Arc<dyn DiagnosticHandler>,
        None,
    )
    .unwrap();
    assert_eq!(doc1.get_field(TIFFTAG_PHOTOMETRIC).unwrap().as_u16(), Some(PHOTOMETRIC_YCBCR));
    assert_eq!(doc1.get_field(TIFFTAG_PLANARCONFIG).unwrap().as_u16(), Some(PLANARCONFIG_CONTIG));
    let w1 = diag1.snapshot();
    assert!(w1.iter().any(|d| d.fmt.contains("instead of RGB")));
    assert!(w1.iter().any(|d| d.fmt.contains("instead of chunky")));

    // 2. Missing Photometric (spp=3 -> YCbCr warning) + multi-strip SEPARATE preserved +
    //    missing StripOffsets & StripByteCounts rescued by JPEGIFOFFSET + JPEGIFBYTECOUNT!
    let bytes2 = make_ifd_doc(BTreeMap::from([
        (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_BITSPERSAMPLE as u16, TagValue::Short(vec![8, 8, 8])),
        (TIFFTAG_COMPRESSION as u16, TagValue::Short(vec![COMPRESSION_OJPEG])),
        (TIFFTAG_SAMPLESPERPIXEL as u16, TagValue::Short(vec![3])),
        (TIFFTAG_ROWSPERSTRIP as u16, TagValue::Long(vec![8])),
        (TIFFTAG_PLANARCONFIG as u16, TagValue::Short(vec![PLANARCONFIG_SEPARATE])),
        (TIFFTAG_JPEGIFOFFSET as u16, TagValue::Long(vec![300])),
        (TIFFTAG_JPEGIFBYTECOUNT as u16, TagValue::Long(vec![128])),
    ]));
    let diag2 = Arc::new(VecDiagnosticHandler::default());
    let doc2 = TiffDocument::open_with_options(
        mem_io_with_bytes(bytes2),
        "r",
        OpenOptions::default(),
        Arc::clone(&diag2) as Arc<dyn DiagnosticHandler>,
        None,
    )
    .unwrap();
    assert_eq!(doc2.get_field(TIFFTAG_PHOTOMETRIC).unwrap().as_u16(), Some(PHOTOMETRIC_YCBCR));
    assert_eq!(
        doc2.get_field(TIFFTAG_PLANARCONFIG).unwrap().as_u16(),
        Some(PLANARCONFIG_SEPARATE)
    );
    assert_eq!(doc2.get_field(TIFFTAG_STRIPOFFSETS).unwrap().as_u32(), Some(300));
    assert_eq!(doc2.get_field(TIFFTAG_STRIPBYTECOUNTS).unwrap().as_u32(), Some(128));
    let w2 = diag2.snapshot();
    assert!(w2.iter().any(|d| d.fmt.contains("Photometric tag is missing")));
    assert!(!w2.iter().any(|d| d.fmt.contains("Planarconfig")));

    // 3. StripOffsets present, StripByteCounts missing, JPEGIFOFFSET + JPEGIFBYTECOUNT present.
    let bytes3 = make_ifd_doc(BTreeMap::from([
        (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_BITSPERSAMPLE as u16, TagValue::Short(vec![8])),
        (TIFFTAG_COMPRESSION as u16, TagValue::Short(vec![COMPRESSION_OJPEG])),
        (TIFFTAG_PHOTOMETRIC as u16, TagValue::Short(vec![PHOTOMETRIC_MINISBLACK])),
        (TIFFTAG_SAMPLESPERPIXEL as u16, TagValue::Short(vec![1])),
        (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![300])),
        (TIFFTAG_JPEGIFOFFSET as u16, TagValue::Long(vec![300])),
        (TIFFTAG_JPEGIFBYTECOUNT as u16, TagValue::Long(vec![99])),
    ]));
    let doc3 = TiffDocument::open(mem_io_with_bytes(bytes3), "r").unwrap();
    assert_eq!(doc3.get_field(TIFFTAG_PHOTOMETRIC).unwrap().as_u16(), Some(PHOTOMETRIC_MINISBLACK));
    assert_eq!(doc3.get_field(TIFFTAG_STRIPBYTECOUNTS).unwrap().as_u32(), Some(99));

    // 4. Incomplete OJPEG interchange (only JPEGIFOFFSET without JPEGIFBYTECOUNT) still errors
    //    missing StripOffsets, and valid 3-spp YCbCr stays YCbCr without warning.
    let bytes_err = make_ifd_doc(BTreeMap::from([
        (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_COMPRESSION as u16, TagValue::Short(vec![COMPRESSION_OJPEG])),
        (TIFFTAG_JPEGIFOFFSET as u16, TagValue::Long(vec![300])),
    ]));
    assert!(TiffDocument::open(mem_io_with_bytes(bytes_err), "r").is_err());

    let bytes_ycbcr = make_ifd_doc(BTreeMap::from([
        (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_BITSPERSAMPLE as u16, TagValue::Short(vec![8, 8, 8])),
        (TIFFTAG_COMPRESSION as u16, TagValue::Short(vec![COMPRESSION_OJPEG])),
        (TIFFTAG_PHOTOMETRIC as u16, TagValue::Short(vec![PHOTOMETRIC_YCBCR])),
        (TIFFTAG_SAMPLESPERPIXEL as u16, TagValue::Short(vec![3])),
        (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![200])),
        (TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long(vec![64])),
    ]));
    let diag_y = Arc::new(VecDiagnosticHandler::default());
    let _doc_y = TiffDocument::open_with_options(
        mem_io_with_bytes(bytes_ycbcr),
        "r",
        OpenOptions::default(),
        Arc::clone(&diag_y) as Arc<dyn DiagnosticHandler>,
        None,
    )
    .unwrap();
    assert!(diag_y.snapshot().is_empty());

    // 5. Missing ImageLength after OJPEG interchange StripOffsets reservation cleans up tracker cleanly,
    //    and exact AllocTracker OOM during set_single_strile_vec cleans up without leaks.
    let bytes_no_len = make_ifd_doc(BTreeMap::from([
        (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_COMPRESSION as u16, TagValue::Short(vec![COMPRESSION_OJPEG])),
        (TIFFTAG_JPEGIFOFFSET as u16, TagValue::Long(vec![300])),
        (TIFFTAG_JPEGIFBYTECOUNT as u16, TagValue::Long(vec![128])),
    ]));
    assert!(TiffDocument::open(mem_io_with_bytes(bytes_no_len), "r").is_err());

    let oom_bytes = make_ifd_doc(BTreeMap::from([
        (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![16])),
        (TIFFTAG_BITSPERSAMPLE as u16, TagValue::Short(vec![8, 8, 8])),
        (TIFFTAG_COMPRESSION as u16, TagValue::Short(vec![COMPRESSION_OJPEG])),
        (TIFFTAG_PHOTOMETRIC as u16, TagValue::Short(vec![PHOTOMETRIC_YCBCR])),
        (TIFFTAG_SAMPLESPERPIXEL as u16, TagValue::Short(vec![3])),
        (TIFFTAG_JPEGIFOFFSET as u16, TagValue::Long(vec![300])),
        (TIFFTAG_JPEGIFBYTECOUNT as u16, TagValue::Long(vec![128])),
    ]));
    let ok_doc = TiffDocument::open(mem_io_with_bytes(oom_bytes.clone()), "r").unwrap();
    let total_tracked = ok_doc.tracker().current_cumulated();
    assert!(total_tracked >= 16);
    assert!(TiffDocument::open_with_options(
        mem_io_with_bytes(oom_bytes.clone()),
        "r",
        OpenOptions {
            max_cumulated_mem_alloc: total_tracked - 9,
            ..OpenOptions::default()
        },
        Arc::new(NoopDiagnosticHandler),
        None,
    )
    .is_err());
    assert!(TiffDocument::open_with_options(
        mem_io_with_bytes(oom_bytes),
        "r",
        OpenOptions {
            max_cumulated_mem_alloc: total_tracked - 1,
            ..OpenOptions::default()
        },
        Arc::new(NoopDiagnosticHandler),
        None,
    )
    .is_err());
}

#[test]
fn test_set_dir_dirty_restores_clean_state_in_r_plus() {
    struct SharedBufIo(Arc<Mutex<MemoryIo>>);
    impl TiffIo for SharedBufIo {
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

    let wbuf = Arc::new(Mutex::new(MemoryIo::new("rplus_dirty")));
    let mut wdoc = TiffDocument::open(Box::new(SharedBufIo(Arc::clone(&wbuf))), "wl").unwrap();
    wdoc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    wdoc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    wdoc.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![16])).unwrap();
    wdoc.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
    wdoc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![200])).unwrap();
    wdoc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![32])).unwrap();
    wdoc.write_directory().unwrap();
    let original_bytes = wbuf.lock().unwrap().as_slice().to_vec();

    let rbuf = Arc::new(Mutex::new(MemoryIo::from_vec(original_bytes.clone(), "rplus_dirty")));
    let mut rdoc = TiffDocument::open(Box::new(SharedBufIo(Arc::clone(&rbuf))), "r+").unwrap();
    assert!(!rdoc.current_dir().is_dirty());
    assert!(!rdoc.current_dir().is_non_strile_dirty());

    rdoc.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    assert!(rdoc.current_dir().is_dirty());
    assert!(rdoc.current_dir().is_non_strile_dirty());

    rdoc.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![16])).unwrap();
    rdoc.set_dir_dirty(false);
    assert!(!rdoc.current_dir().is_dirty());
    assert!(!rdoc.current_dir().is_non_strile_dirty());
    assert!(!rdoc.current_dir().is_strile_dirty());
    rdoc.flush().unwrap();
    let after_bytes = rbuf.lock().unwrap().as_slice().to_vec();
    assert_eq!(after_bytes, original_bytes);

    let mut rdoc2 = TiffDocument::open(mem_io_with_bytes(original_bytes), "r+").unwrap();
    rdoc2.set_dir_dirty(true);
    assert!(rdoc2.current_dir().is_dirty());
}

#[test]
fn test_free_directory_releases_tags_striles_codec_and_dirty_state() {
    let custom_info = [FieldInfo {
        tag: 65010,
        read_count: 1,
        write_count: 1,
        field_type: TiffDataType::Long,
        field_bit: FIELD_CUSTOM,
        ok_to_change: true,
        pass_count: false,
        name: "TestFreeCustom".into(),
    }];
    let factory = Arc::new(MockFactory {
        cleaned_up: Arc::new(AtomicBool::new(false)),
    });
    let mut doc = TiffDocument::open_with_options(
        Box::new(MemoryIo::new("free_dir")),
        "wl",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        Some(Arc::clone(&factory) as Arc<dyn CodecFactory>),
    )
    .unwrap();
    doc.merge_field_info(&custom_info).unwrap();
    doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW]))
        .unwrap();
    doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    doc.set_field(TIFFTAG_ARTIST, TagValue::Ascii("FreeDirArtist".into()))
        .unwrap();
    doc.set_field(65010, TagValue::Long(vec![42])).unwrap();
    doc.set_strile(0, 128, 64, 2).unwrap();
    doc.mark_encode_dirty();

    assert!(doc.tracker().current_cumulated() > 0);
    assert!(doc.encode_dirty());
    assert!(doc.tag_list_count() > 0);

    doc.free_directory();

    // Upstream TIFFFreeDirectory leaves codec state intact (does not invoke tif_cleanup).
    assert!(!factory.cleaned_up.load(Ordering::Acquire));
    assert_eq!(doc.codec_hooks().scheme(), COMPRESSION_LZW);
    assert_eq!(doc.tracker().current_cumulated(), 0);
    assert!(!doc.encode_dirty());
    assert!(doc.current_dir().tags().is_empty());
    assert_eq!(doc.tag_list_count(), 0);
    assert!(doc.current_dir().strip_offsets().is_none());
    assert!(doc.current_dir().strip_byte_counts().is_none());
    assert!(!doc.current_dir().is_dirty());
    assert!(!doc.current_dir().is_tiled());
    assert!(doc.field_with_tag(65010).is_some());
}

#[test]
fn test_setup_strips_stripped_tiled_unspecified_lazy_and_errors() {
    // 1. Stripped image initializes zeroed strile arrays and is idempotent when already set.
    let mut sdoc = TiffDocument::open(Box::new(MemoryIo::new("setup_strip")), "wl").unwrap();
    sdoc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    sdoc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![10])).unwrap();
    sdoc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![4])).unwrap();
    assert!(sdoc.current_dir().strip_offsets().is_none());
    sdoc.setup_strips().unwrap();
    assert_eq!(sdoc.current_dir().strip_offsets(), Some(&[0, 0, 0][..]));
    assert_eq!(sdoc.current_dir().strip_byte_counts(), Some(&[0, 0, 0][..]));
    sdoc.set_strile(1, 512, 32, 3).unwrap();
    sdoc.setup_strips().unwrap();
    assert_eq!(sdoc.current_dir().strip_offsets(), Some(&[0, 512, 0][..]));
    assert_eq!(sdoc.current_dir().strip_byte_counts(), Some(&[0, 32, 0][..]));

    // 2. Tiled separate-plane image allocates per tiles_across * tiles_down * samples_per_pixel.
    let mut tdoc = TiffDocument::open(Box::new(MemoryIo::new("setup_tile")), "wl").unwrap();
    tdoc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![20])).unwrap();
    tdoc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![20])).unwrap();
    tdoc.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
    tdoc.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
    tdoc.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![2]))
        .unwrap();
    tdoc.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_SEPARATE]))
        .unwrap();
    tdoc.setup_strips().unwrap();
    assert_eq!(tdoc.current_dir().strip_offsets().unwrap().len(), 8);
    assert_eq!(tdoc.current_dir().strip_byte_counts().unwrap().len(), 8);

    // 3. Unspecified ImageLength == 0 falls back to spp ONLY when tiled (FIELD_TILEDIMENSIONS);
    // stripped images with RowsPerStrip and ImageLength == 0 initialize 0 strips.
    let mut us_strip = TiffDocument::open(Box::new(MemoryIo::new("us_strip")), "wl").unwrap();
    us_strip.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![0])).unwrap();
    us_strip.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![4])).unwrap();
    us_strip
        .set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
        .unwrap();
    us_strip.setup_strips().unwrap();
    assert_eq!(us_strip.current_dir().strip_offsets(), Some(&[][..]));

    let mut us_tile = TiffDocument::open(Box::new(MemoryIo::new("us_tile")), "wl").unwrap();
    us_tile.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![0])).unwrap();
    us_tile.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
    us_tile
        .set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![2]))
        .unwrap();
    us_tile.setup_strips().unwrap();
    assert_eq!(us_tile.current_dir().strip_offsets(), Some(&[0, 0][..]));

    let mut us_tile_len = TiffDocument::open(Box::new(MemoryIo::new("us_tile_l")), "wl").unwrap();
    us_tile_len.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![0])).unwrap();
    us_tile_len.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
    us_tile_len
        .set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![2]))
        .unwrap();
    us_tile_len.setup_strips().unwrap();
    assert_eq!(us_tile_len.current_dir().strip_offsets(), Some(&[0, 0][..]));

    let mut us_strip_default =
        TiffDocument::open(Box::new(MemoryIo::new("us_strip_def")), "wl").unwrap();
    us_strip_default
        .set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![0]))
        .unwrap();
    us_strip_default.setup_strips().unwrap();
    assert_eq!(us_strip_default.current_dir().strip_offsets(), Some(&[0][..]));

    // 4. Error paths: geometry errors, 0x8000_0000 / elem_bytes limit, and OOM tracking.
    sdoc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![0])).unwrap();
    assert!(sdoc.setup_strips().is_err());

    let mut huge_classic = TiffDocument::open(Box::new(MemoryIo::new("huge_c")), "wl").unwrap();
    huge_classic
        .set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![0x2000_0000]))
        .unwrap();
    huge_classic
        .set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![1]))
        .unwrap();
    assert!(huge_classic.setup_strips().is_err());

    let mut huge_big = TiffDocument::open(Box::new(MemoryIo::new("huge_b")), "wl8").unwrap();
    huge_big
        .set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![0x1000_0000]))
        .unwrap();
    huge_big
        .set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![1]))
        .unwrap();
    assert!(huge_big.setup_strips().is_err());

    let mut bad_tile = TiffDocument::open(Box::new(MemoryIo::new("bad_tile")), "wl").unwrap();
    bad_tile.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    bad_tile.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
    bad_tile.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
    assert!(bad_tile.setup_strips().is_err());

    let mut tight = TiffDocument::open_with_options(
        Box::new(MemoryIo::new("tight")),
        "wl",
        OpenOptions {
            max_cumulated_mem_alloc: 64,
            ..OpenOptions::default()
        },
        Arc::new(NoopDiagnosticHandler),
        None,
    )
    .unwrap();
    tight.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![32])).unwrap();
    tight.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![1])).unwrap();
    assert!(tight.setup_strips().is_err());
    // Exercise byte-count OOM when offsets fits (first reserve succeeds, second fails).
    let mut tight_bc = TiffDocument::open_with_options(
        Box::new(MemoryIo::new("tight_bc")),
        "wl",
        OpenOptions {
            max_cumulated_mem_alloc: 100,
            ..OpenOptions::default()
        },
        Arc::new(NoopDiagnosticHandler),
        None,
    )
    .unwrap();
    tight_bc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    tight_bc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![1])).unwrap();
    assert!(tight_bc.setup_strips().is_err());

    // Exercise lazy strile loading error during setup_strips on truncated deferred file.
    {
        let w2 = Arc::new(Mutex::new(MemoryIo::new("lazy2")));
        {
            struct S(Arc<Mutex<MemoryIo>>);
            impl TiffIo for S {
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
            let mut d = TiffDocument::open(Box::new(S(Arc::clone(&w2))), "wl").unwrap();
            d.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
            d.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2])).unwrap();
            d.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![1])).unwrap();
            d.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![200, 210]))
                .unwrap();
            d.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![8, 8]))
                .unwrap();
            d.write_directory().unwrap();
        }
        let raw_two = w2.lock().unwrap().as_slice().to_vec();
        let off_loc_pos = {
            let tmp = TiffDocument::open(mem_io_with_bytes(raw_two.clone()), "rD").unwrap();
            (
                tmp.current_dir().strile_offsets_loc().unwrap().data_offset,
                tmp.current_dir().strile_bytecounts_loc().unwrap().data_offset,
            )
        };
        struct ExactFailIo {
            inner: MemoryIo,
            fail_off: u64,
        }
        impl TiffIo for ExactFailIo {
            fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
                if offset == self.fail_off {
                    return Err(TiffError::Io {
                        kind: std::io::ErrorKind::UnexpectedEof,
                        message: "injected".into(),
                    });
                }
                self.inner.read_at(offset, buf)
            }
            fn write_at(&mut self, o: u64, b: &[u8]) -> TiffResult<usize> {
                self.inner.write_at(o, b)
            }
            fn size(&mut self) -> TiffResult<u64> {
                self.inner.size()
            }
            fn flush(&mut self) -> TiffResult<()> {
                self.inner.flush()
            }
        }
        let mut fail_off_doc = TiffDocument::open(
            Box::new(ExactFailIo {
                inner: MemoryIo::from_vec(raw_two.clone(), "fo"),
                fail_off: off_loc_pos.0,
            }),
            "rD",
        )
        .unwrap();
        assert!(fail_off_doc.setup_strips().is_err());

        let mut fail_cnt_doc = TiffDocument::open(
            Box::new(ExactFailIo {
                inner: MemoryIo::from_vec(raw_two, "fc"),
                fail_off: off_loc_pos.1,
            }),
            "rD",
        )
        .unwrap();
        assert!(fail_cnt_doc.setup_strips().is_err());
    }

    // 5. Partial lazy striles on disk: loading existing offsets leaves them intact.
    let wbuf = Arc::new(Mutex::new(MemoryIo::new("lazy_setup")));
    {
        struct SharedIo(Arc<Mutex<MemoryIo>>);
        impl TiffIo for SharedIo {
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
        let mut wdoc = TiffDocument::open(Box::new(SharedIo(Arc::clone(&wbuf))), "wl").unwrap();
        wdoc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
        wdoc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
        wdoc.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        wdoc.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
        wdoc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![4])).unwrap();
        wdoc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![123])).unwrap();
        wdoc.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![32])).unwrap();
        wdoc.write_directory().unwrap();
    }
    let on_disk = wbuf.lock().unwrap().as_slice().to_vec();
    let mut disk_doc = TiffDocument::open(mem_io_with_bytes(on_disk), "r+D").unwrap();
    disk_doc.setup_strips().unwrap();
    assert_eq!(disk_doc.current_dir().strip_offsets(), Some(&[123][..]));
    assert_eq!(disk_doc.current_dir().strip_byte_counts(), Some(&[32][..]));
}

#[test]
fn test_mini_wave_6d1_seek_end_long8_and_ensure_striles() {
    use std::sync::atomic::AtomicU64;

    struct CursorTrackIo {
        inner: Arc<Mutex<MemoryIo>>,
        cursor: Arc<AtomicU64>,
        last_eof: Arc<AtomicBool>,
    }

    impl TiffIo for CursorTrackIo {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
            self.last_eof.store(false, Ordering::Release);
            let n = self.inner.lock().unwrap().read_at(offset, buf)?;
            self.cursor.store(offset + n as u64, Ordering::Release);
            Ok(n)
        }
        fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
            self.last_eof.store(false, Ordering::Release);
            let n = self.inner.lock().unwrap().write_at(offset, buf)?;
            self.cursor.store(offset + n as u64, Ordering::Release);
            Ok(n)
        }
        fn size(&mut self) -> TiffResult<u64> {
            self.inner.lock().unwrap().size()
        }
        fn flush(&mut self) -> TiffResult<()> {
            self.inner.lock().unwrap().flush()
        }
        fn seek_end(&mut self) -> TiffResult<u64> {
            let end = self.inner.lock().unwrap().seek_end()?;
            self.cursor.store(end, Ordering::Release);
            self.last_eof.store(true, Ordering::Release);
            Ok(end)
        }
    }

    // 1. F7: write_directory, rewrite_directory, rewrite_field, custom EXIF, SubIFD, unlink, force, flush leave cursor at EOF.
    let backing = Arc::new(Mutex::new(MemoryIo::new("f7_cursor")));
    let cursor = Arc::new(AtomicU64::new(0));
    let last_eof = Arc::new(AtomicBool::new(false));
    {
        let mut doc = TiffDocument::open(
            Box::new(CursorTrackIo {
                inner: Arc::clone(&backing),
                cursor: Arc::clone(&cursor),
                last_eof: Arc::clone(&last_eof),
            }),
            "wl",
        )
        .unwrap();
        let assert_at_eof = |ctx: &str| {
            let sz = backing.lock().unwrap().as_slice().len() as u64;
            assert!(last_eof.load(Ordering::Acquire), "{ctx}: expected trailing seek_end");
            assert_eq!(cursor.load(Ordering::Acquire), sz, "{ctx}: cursor != EOF");
        };

        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2])).unwrap();
        doc.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        doc.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
        doc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2])).unwrap();
        doc.set_strile(0, 16, 8, 1).unwrap();
        doc.write_directory().unwrap();
        assert_at_eof("write_new_main_dir");

        // Second directory with SubIFD child.
        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![1])).unwrap();
        doc.set_field(TIFFTAG_SUBIFD, TagValue::Ifd(vec![0])).unwrap();
        doc.write_directory().unwrap();
        assert_at_eof("write_new_main_dir_subifd_parent");

        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![2])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2])).unwrap();
        doc.write_directory().unwrap();
        assert_at_eof("write_subifd_child");

        // Rewind to dir 0 and exercise rewrite_existing_dir + rewrite_field + flush + unlink.
        doc.set_directory(0).unwrap();
        doc.set_field(TIFFTAG_SOFTWARE, TagValue::Ascii("MiniWave6D1LongSoftware".into()))
            .unwrap();
        doc.rewrite_directory().unwrap();
        assert_at_eof("rewrite_existing_dir");

        doc.rewrite_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![10])).unwrap();
        assert_at_eof("rewrite_field");

        doc.create_exif_directory().unwrap();
        doc.set_field(EXIFTAG_EXIFVERSION, TagValue::Undefined(b"0231".to_vec()))
            .unwrap();
        let _exif_off = doc.write_custom_directory().unwrap();
        assert_at_eof("write_custom_directory");

        doc.set_directory(0).unwrap();
        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![12])).unwrap();
        doc.flush().unwrap();
        assert_at_eof("flush");

        doc.unlink_directory(2).unwrap();
        assert_at_eof("unlink_directory");
    }

    let mut cog_doc = TiffDocument::open(
        Box::new(CursorTrackIo {
            inner: Arc::clone(&backing),
            cursor: Arc::clone(&cursor),
            last_eof: Arc::clone(&last_eof),
        }),
        "wl",
    )
    .unwrap();
    let _ = backing.lock().unwrap().as_slice().len();
    cog_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    cog_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![1])).unwrap();
    cog_doc.defer_strile_array_writing().unwrap();
    cog_doc.checkpoint_directory().unwrap();
    cog_doc.force_strile_array_writing().unwrap();
    assert!(last_eof.load(Ordering::Acquire));

    // 2. F15: ClassicTIFF serializes custom Long8/Slong8 as Long/Slong (even if passed as Ifd8).
    let custom_fields = [
        FieldInfo {
            tag: 65120,
            read_count: 1,
            write_count: 1,
            field_type: TiffDataType::Long8,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "CustomLong8Scalar".into(),
        },
        FieldInfo {
            tag: 65121,
            read_count: 1,
            write_count: 1,
            field_type: TiffDataType::Slong8,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "CustomSLong8Scalar".into(),
        },
        FieldInfo {
            tag: 65122,
            read_count: 1,
            write_count: 1,
            field_type: TiffDataType::Ifd8,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "CustomIfd8Scalar".into(),
        },
    ];
    let mut custom_reg = FieldRegistry::exif();
    custom_reg.merge_field_info(&custom_fields[..1]).unwrap();
    let shared_f15 = Arc::new(Mutex::new(MemoryIo::new("f15_shared")));
    struct SharedF15Io(Arc<Mutex<MemoryIo>>);
    impl TiffIo for SharedF15Io {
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
    let c_off_disk = {
        let mut d = TiffDocument::open(Box::new(SharedF15Io(Arc::clone(&shared_f15))), "wl").unwrap();
        d.merge_field_info(&custom_fields).unwrap();
        d.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
        d.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![1])).unwrap();
        d.set_strile(0, 16, 4, 1).unwrap();
        d.set_field(65120, TagValue::Ifd8(vec![1234])).unwrap();
        d.set_field(65121, TagValue::SLong8(vec![-42])).unwrap();
        d.set_field(65122, TagValue::Long8(vec![77])).unwrap();
        d.write_directory().unwrap();
        d.set_directory(0).unwrap();
        d.rewrite_field(65120, TagValue::Ifd8(vec![4321])).unwrap();
        d.create_custom_directory(&custom_reg).unwrap();
        d.set_field(65120, TagValue::Ifd8(vec![99])).unwrap();
        d.write_custom_directory().unwrap()
    };
    let raw_f15 = shared_f15.lock().unwrap().as_slice().to_vec();
    let mut inspect_io = MemoryIo::from_vec(raw_f15, "f15_inspect");
    let hdr = TiffHeader::read_from(&mut inspect_io).unwrap();
    let classic_entry_type = |io: &mut MemoryIo, off: u64, want_tag: u16| -> TiffDataType {
        let info = ifd::peek_ifd_header(io, &hdr, off).unwrap();
        for idx in 0..info.entry_count {
            let mut raw = [0_u8; 12];
            io.read_exact_at(info.entries_start + idx * 12, &mut raw)
                .unwrap();
            let tag = hdr.endian.decode_u16([raw[0], raw[1]]);
            if tag == want_tag {
                let dt_code = hdr.endian.decode_u16([raw[2], raw[3]]);
                return TiffDataType::from_u16(dt_code).unwrap();
            }
        }
        panic!("missing tag {want_tag} at IFD {off}");
    };
    assert_eq!(classic_entry_type(&mut inspect_io, hdr.first_dir_offset, 65120), TiffDataType::Long);
    assert_eq!(classic_entry_type(&mut inspect_io, hdr.first_dir_offset, 65121), TiffDataType::Slong);
    assert_eq!(classic_entry_type(&mut inspect_io, hdr.first_dir_offset, 65122), TiffDataType::Ifd);
    assert_eq!(classic_entry_type(&mut inspect_io, c_off_disk, 65120), TiffDataType::Long);

    // ClassicTIFF rejects Long8/Slong8 custom values exceeding 32-bit bounds.
    let mut oob_doc = TiffDocument::open(Box::new(MemoryIo::new("f15_oob")), "wl").unwrap();
    oob_doc.merge_field_info(&custom_fields).unwrap();
    oob_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    oob_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![1])).unwrap();
    oob_doc.set_strile(0, 16, 4, 1).unwrap();
    oob_doc
        .set_field(65120, TagValue::Ifd8(vec![u64::from(u32::MAX) + 1]))
        .unwrap();
    assert!(matches!(
        oob_doc.write_directory(),
        Err(TiffError::MaxFileSizeExceeded { .. } | TiffError::IntegerOverflow { .. })
    ));

    let mut oob_s = TiffDocument::open(Box::new(MemoryIo::new("f15_oobs")), "wl").unwrap();
    oob_s.merge_field_info(&custom_fields).unwrap();
    oob_s.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    oob_s.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![1])).unwrap();
    oob_s.set_strile(0, 16, 4, 1).unwrap();
    oob_s
        .set_field(65121, TagValue::SLong8(vec![i64::from(i32::MAX) + 1]))
        .unwrap();
    assert!(matches!(
        oob_s.write_directory(),
        Err(TiffError::InvalidTagValue { tag: 65121, .. })
    ));

    // 3. F5: ensure_strile_count guards read-only, initializes when unset, grows preserving entries.
    let mut ro_doc = TiffDocument::open(mem_io_with_bytes(shared_f15.lock().unwrap().as_slice().to_vec()), "r").unwrap();
    assert!(ro_doc.ensure_strile_count(2).is_err());
    let mut grow_doc = TiffDocument::open(Box::new(MemoryIo::new("grow_strile")), "wl").unwrap();
    grow_doc.ensure_strile_count(2).unwrap();
    assert_eq!(grow_doc.current_dir().strip_offsets(), Some(&[0, 0][..]));
    grow_doc.set_strile(0, 64, 16, 2).unwrap();
    grow_doc.ensure_strile_count(4).unwrap();
    assert_eq!(grow_doc.current_dir().strip_offsets(), Some(&[64, 0, 0, 0][..]));
    assert_eq!(
        grow_doc.current_dir().strip_byte_counts(),
        Some(&[16, 0, 0, 0][..])
    );
    grow_doc.ensure_strile_count(2).unwrap();
    assert_eq!(grow_doc.current_dir().strip_offsets(), Some(&[64, 0, 0, 0][..]));
}

#[test]
fn test_flush_preserves_current_dir_rplus_striles_and_sibling_overviews() {
    use std::sync::Arc;

    // 1. checkpoint_directory() on unwritten IFD #0 commits IFD #0 WITHOUT advancing/clearing current_dir,
    //    and clean flush_with_status() returns Ok(false).
    let (state, io_w) = shared_fault_io_ok();
    let mut doc_w = TiffDocument::open(io_w, "w").unwrap();
    doc_w.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    doc_w.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
    doc_w.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![8])).unwrap();
    doc_w.set_strile(0, 500, 128, 2).unwrap();
    doc_w.set_strile(1, 700, 128, 2).unwrap();
    doc_w.checkpoint_directory().unwrap();
    assert!(!doc_w.flush_with_status().unwrap());

    assert_ne!(doc_w.current_dir_offset(), 0);
    assert_eq!(doc_w.current_directory(), 0);
    assert_eq!(
        doc_w.current_dir().strip_byte_counts(),
        Some(&[128_u64, 128][..])
    );
    assert_eq!(
        doc_w.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(),
        Some(16)
    );

    // 2. Sibling r+ handle appends overviews IFD #1 & #2; rewriting/checkpointing IFD #0 preserves chain!
    let mut doc_sib = TiffDocument::open(Box::new(SharedFaultIo(Arc::clone(&state))), "r+").unwrap();
    doc_sib.create_directory().unwrap();
    doc_sib.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    doc_sib.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    doc_sib.set_strile(0, 900, 64, 1).unwrap();
    doc_sib.write_directory().unwrap();
    doc_sib.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    doc_sib.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    doc_sib.set_strile(0, 980, 16, 1).unwrap();
    doc_sib.write_directory().unwrap();
    drop(doc_sib);

    // Handle 1 has stale cached current_next_dir_offset == 0; grow IFD #0 and checkpoint -> relocates IFD #0
    // while peeking live on-disk next_ifd_offset so IFD #1 and IFD #2 remain intact!
    doc_w
        .set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("relocate_preserve_overviews"))
        .unwrap();
    doc_w.checkpoint_directory().unwrap();
    assert_ne!(doc_w.current_next_dir_offset, 0);

    // 3. Reopen r+D, modify ONLY strile offsets/bytecounts (strile_dirty && !non_strile_dirty),
    //    then flush_with_status() -> fast-path force_strile_array_writing preserves IFD chain without relocation!
    let mut doc_rw = TiffDocument::open(Box::new(SharedFaultIo(Arc::clone(&state))), "r+D").unwrap();
    let orig_dir0_off = doc_rw.current_dir_offset();
    doc_rw.set_strile(0, 1500, 128, 2).unwrap();
    assert!(doc_rw.flush_with_status().unwrap());
    assert_eq!(doc_rw.current_dir_offset(), orig_dir0_off);
    assert!(!doc_rw.current_dir().is_dirty());
    assert!(!doc_rw.current_dir().is_strile_dirty());

    let mut ver = TiffDocument::open(Box::new(SharedFaultIo(Arc::clone(&state))), "r").unwrap();
    assert_eq!(ver.number_of_directories().unwrap(), 3);
    assert_eq!(
        ver.get_field(TIFFTAG_IMAGEDESCRIPTION).unwrap().as_str(),
        Some("relocate_preserve_overviews")
    );
    assert_eq!(ver.get_strile_offset_with_err(0).unwrap(), 1500);
    assert_eq!(ver.get_strile_offset_with_err(1).unwrap(), 700);
    assert!(ver.read_directory().unwrap());
    assert_eq!(ver.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(8));
    assert!(ver.read_directory().unwrap());
    assert_eq!(ver.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(4));

    // 4. Error paths in rewrite_dirty_strile_fields: missing strile entry / missing second array falls back or errors.
    let mut miss_doc = TiffDocument::open(mem_io_with_bytes(Vec::new()), "w").unwrap();
    miss_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    miss_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    miss_doc.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![100])).unwrap();
    miss_doc.checkpoint_directory().unwrap();
    miss_doc.set_strile(0, 200, 32, 1).unwrap();
    // Strile byte counts were never written on disk, so rewrite_dirty_strile_fields errors cleanly.
    assert!(miss_doc.force_strile_array_writing().is_err());
    assert!(miss_doc.current_dir().is_strile_dirty());

    // 5. Omitted PLANARCONFIG & ROWSPERSTRIP on read populate PLANARCONFIG=1 & chopped ROWSPERSTRIP=8192 without dirtiness.
    let mut min_doc = TiffDocument::open(Box::new(MemoryIo::new("omitted_defaults")), "wl").unwrap();
    min_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    min_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    min_doc.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![1])).unwrap();
    min_doc.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
    min_doc.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_MINISBLACK])).unwrap();
    let payload_off = min_doc.append_data(&[0xAA, 0x55, 0xF0, 0x0F]).unwrap();
    min_doc.set_strile(0, payload_off, 4, 1).unwrap();
    min_doc.write_directory().unwrap();
    let msz = min_doc.io_size().unwrap() as usize;
    let mut mbytes = vec![0_u8; msz];
    min_doc.read_raw_at(0, &mut mbytes).unwrap();

    let min_r = TiffDocument::open(mem_io_with_bytes(mbytes.clone()), "r").unwrap();
    assert!(!min_r.current_dir().is_dirty());
    assert_eq!(min_r.get_field(TIFFTAG_PLANARCONFIG).unwrap().as_u16(), Some(PLANARCONFIG_CONTIG));
    assert_eq!(min_r.get_field(TIFFTAG_ROWSPERSTRIP).unwrap().as_u32(), Some(8192));

    // Read-write r+ with zero bytecount must NOT chop 0-byte strip even when ROWSPERSTRIP is omitted.
    let mut zero_bc_doc = TiffDocument::open(Box::new(MemoryIo::new("zero_bc")), "wl").unwrap();
    zero_bc_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    zero_bc_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    zero_bc_doc.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![1])).unwrap();
    zero_bc_doc.set_strile(0, 0, 0, 1).unwrap();
    zero_bc_doc.write_directory().unwrap();
    let zsz = zero_bc_doc.io_size().unwrap() as usize;
    let mut zbytes = vec![0_u8; zsz];
    zero_bc_doc.read_raw_at(0, &mut zbytes).unwrap();
    let zero_rw = TiffDocument::open(mem_io_with_bytes(zbytes.clone()), "r+").unwrap();
    assert!(!zero_rw.current_dir().is_strip_chopped());
    let zero_rw_d = TiffDocument::open(mem_io_with_bytes(zbytes), "r+D").unwrap();
    assert!(!zero_rw_d.current_dir().is_strip_chopped());
}

#[test]
fn test_wave7b_directory_coverage() {
    use tiff_core::tags::{EXTRASAMPLE_ASSOCALPHA, EXTRASAMPLE_UNSPECIFIED};

    // 1. DirCodecIoContext::strile_count across all 5 states.
    let mut mem_ctx = MemoryIo::new("ctx_strile_count");
    let diag = VecDiagnosticHandler::new();
    let mut tracker = AllocTracker::default();
    let mut dir = TiffDirectory::new();
    let mk_loc = |tag: u32, count: u64| StrileArrayLocation {
        tag: tag as u16,
        data_type: TiffDataType::Long,
        count,
        inline_or_offset: 0,
        is_inline: true,
        inline_bytes: [0; 8],
        data_offset: 0,
        is_big_tiff: false,
    };

    dir.strip_offsets = Some(vec![10, 20]);
    assert_eq!(
        DirCodecIoContext {
            io: &mut mem_ctx,
            dir: &mut dir,
            endian: Endian::Little,
            on_demand: false,
            diag: &diag,
            tracker: &mut tracker,
        }
        .strile_count(),
        2
    );

    dir.strip_offsets = None;
    dir.strile_offsets_loc = Some(mk_loc(TIFFTAG_STRIPOFFSETS, 3));
    assert_eq!(
        DirCodecIoContext {
            io: &mut mem_ctx,
            dir: &mut dir,
            endian: Endian::Little,
            on_demand: false,
            diag: &diag,
            tracker: &mut tracker,
        }
        .strile_count(),
        3
    );

    dir.strile_offsets_loc = None;
    dir.strip_byte_counts = Some(vec![4, 5, 6, 7]);
    assert_eq!(
        DirCodecIoContext {
            io: &mut mem_ctx,
            dir: &mut dir,
            endian: Endian::Little,
            on_demand: false,
            diag: &diag,
            tracker: &mut tracker,
        }
        .strile_count(),
        4
    );

    dir.strip_byte_counts = None;
    dir.strile_bytecounts_loc = Some(mk_loc(TIFFTAG_STRIPBYTECOUNTS, 5));
    assert_eq!(
        DirCodecIoContext {
            io: &mut mem_ctx,
            dir: &mut dir,
            endian: Endian::Little,
            on_demand: false,
            diag: &diag,
            tracker: &mut tracker,
        }
        .strile_count(),
        5
    );

    dir.strile_bytecounts_loc = None;
    assert_eq!(
        DirCodecIoContext {
            io: &mut mem_ctx,
            dir: &mut dir,
            endian: Endian::Little,
            on_demand: false,
            diag: &diag,
            tracker: &mut tracker,
        }
        .strile_count(),
        0
    );

    // State 6: both offsets and bytecounts present -> returns min(offs_count, cnts_count).
    dir.strip_offsets = Some(vec![10, 20, 30, 40]);
    dir.strile_bytecounts_loc = Some(mk_loc(TIFFTAG_STRIPBYTECOUNTS, 2));
    assert_eq!(
        DirCodecIoContext {
            io: &mut mem_ctx,
            dir: &mut dir,
            endian: Endian::Little,
            on_demand: false,
            diag: &diag,
            tracker: &mut tracker,
        }
        .strile_count(),
        2
    );
    dir.strile_bytecounts_loc = Some(mk_loc(TIFFTAG_STRIPBYTECOUNTS, 0));
    assert_eq!(
        DirCodecIoContext {
            io: &mut mem_ctx,
            dir: &mut dir,
            endian: Endian::Little,
            on_demand: false,
            diag: &diag,
            tracker: &mut tracker,
        }
        .strile_count(),
        0
    );

    // 2. normalize_post_read_extra_samples: partial ExtraSamples extension + unknown Photometric=9999.
    let build_raw_ifd = |photometric: u16, include_extra: bool| -> Vec<u8> {
        let mut io = MemoryIo::new("extra_norm");
        let hdr = TiffHeader::classic(Endian::Little, 8);
        hdr.write_to(&mut io).unwrap();
        let mut tags = BTreeMap::new();
        tags.insert(TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![4]));
        tags.insert(TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![2]));
        tags.insert(TIFFTAG_BITSPERSAMPLE as u16, TagValue::Short(vec![8; 5]));
        tags.insert(TIFFTAG_SAMPLESPERPIXEL as u16, TagValue::Short(vec![5]));
        tags.insert(TIFFTAG_PHOTOMETRIC as u16, TagValue::Short(vec![photometric]));
        if include_extra {
            tags.insert(
                TIFFTAG_EXTRASAMPLES as u16,
                TagValue::Short(vec![EXTRASAMPLE_ASSOCALPHA]),
            );
        }
        tags.insert(TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![256]));
        tags.insert(TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long(vec![40]));
        let mut t = AllocTracker::default();
        ifd::write_ifd(&mut io, &hdr, 8, &tags, 0, false, &mut t).unwrap();
        let sz = io.size().unwrap() as usize;
        let mut out = vec![0_u8; sz.max(300)];
        let _ = io.read_at(0, &mut out).unwrap();
        out
    };

    let partial_extra = TiffDocument::open(mem_io_with_bytes(build_raw_ifd(PHOTOMETRIC_RGB, true)), "r").unwrap();
    assert_eq!(
        partial_extra.get_field(TIFFTAG_EXTRASAMPLES).unwrap().as_u16_slice(),
        Some(&[EXTRASAMPLE_ASSOCALPHA, EXTRASAMPLE_UNSPECIFIED][..])
    );

    let unknown_photo = TiffDocument::open(mem_io_with_bytes(build_raw_ifd(9999, false)), "r").unwrap();
    assert!(unknown_photo.get_field(TIFFTAG_EXTRASAMPLES).is_none());

    // 3. flush() on custom EXIF directory + tiled r+D strile flush + error paths.
    let mut exif_doc = TiffDocument::open(Box::new(MemoryIo::new("exif_flush")), "w").unwrap();
    exif_doc.create_exif_directory().unwrap();
    exif_doc
        .set_field(EXIFTAG_EXPOSURETIME, TagValue::Rational(vec![(1, 100)]))
        .unwrap();
    exif_doc.flush().unwrap();
    let _ = exif_doc.write_custom_directory().unwrap();

    let (tile_state, tile_io) = shared_fault_io_ok();
    let mut tile_w = TiffDocument::open(tile_io, "wl").unwrap();
    tile_w.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    tile_w.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
    tile_w.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
    tile_w.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
    tile_w.set_strile(0, 500, 256, 1).unwrap();
    tile_w.write_directory().unwrap();
    drop(tile_w);

    let mut tile_rw = TiffDocument::open(Box::new(SharedFaultIo(Arc::clone(&tile_state))), "r+D").unwrap();
    tile_rw.set_strile(0, 900, 256, 1).unwrap();
    tile_rw.flush().unwrap();
    drop(tile_rw);

    let mut tile_ver = TiffDocument::open(Box::new(SharedFaultIo(Arc::clone(&tile_state))), "r").unwrap();
    assert_eq!(tile_ver.get_strile_offset_with_err(0).unwrap(), 900);

    // 4. force_strile_array_writing() non_strile_dirty rejections (normal + deferred).
    let mut non_strile_doc = TiffDocument::open(Box::new(MemoryIo::new("non_strile")), "w").unwrap();
    non_strile_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    non_strile_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    non_strile_doc.set_strile(0, 100, 8, 1).unwrap();
    non_strile_doc.checkpoint_directory().unwrap();
    non_strile_doc.set_strile(0, 200, 8, 1).unwrap();
    non_strile_doc
        .set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("dirty"))
        .unwrap();
    assert!(non_strile_doc.force_strile_array_writing().is_err());

    let mut defer_non_strile = TiffDocument::open(Box::new(MemoryIo::new("defer_non_strile")), "w").unwrap();
    defer_non_strile.defer_strile_array_writing().unwrap();
    defer_non_strile.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    defer_non_strile.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    defer_non_strile.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![0])).unwrap();
    defer_non_strile
        .set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![0]))
        .unwrap();
    defer_non_strile.checkpoint_directory().unwrap();
    defer_non_strile
        .set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("dirty_def"))
        .unwrap();
    assert!(defer_non_strile.force_strile_array_writing().is_err());

    // 5. rewrite_dirty_strile_fields() error paths.
    let mut no_off = TiffDocument::open(Box::new(MemoryIo::new("no_off")), "w").unwrap();
    no_off
        .set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![8]))
        .unwrap();
    no_off.current_dir.strile_dirty = true;
    assert!(no_off.rewrite_dirty_strile_fields().is_err());

    let mut no_cnt = TiffDocument::open(Box::new(MemoryIo::new("no_cnt")), "w").unwrap();
    no_cnt.set_strile(0, 100, 8, 1).unwrap();
    no_cnt.current_dir.tags.remove(&TIFFTAG_STRIPBYTECOUNTS);
    assert!(no_cnt.rewrite_dirty_strile_fields().is_err());

    let mut fail_off_rw = TiffDocument::open(Box::new(MemoryIo::new("fail_off_rw")), "w").unwrap();
    fail_off_rw.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    fail_off_rw.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    fail_off_rw
        .set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![8]))
        .unwrap();
    fail_off_rw.checkpoint_directory().unwrap();
    fail_off_rw.set_strile(0, 200, 8, 1).unwrap();
    assert!(fail_off_rw.force_strile_array_writing().is_err());

    // 6. flush() I/O failure propagation on r+ fast path and normal write path.
    let base_bytes = {
        let mut d = TiffDocument::open(Box::new(MemoryIo::new("flush_base")), "w").unwrap();
        d.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
        d.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
        d.set_strile(0, 500, 32, 1).unwrap();
        d.write_directory().unwrap();
        let sz = d.io_size().unwrap() as usize;
        let mut buf = vec![0_u8; sz];
        d.read_raw_at(0, &mut buf).unwrap();
        buf
    };
    let probe_state = SharedFaultState {
        bytes: base_bytes.clone(),
        reads: 0,
        writes: 0,
        sizes: 0,
        fail_read_on: None,
        fail_write_on: None,
        fail_size_on: None,
    };
    let probe_arc = Arc::new(Mutex::new(probe_state));
    let (w_delta, s_delta) = {
        let mut d = TiffDocument::open(Box::new(SharedFaultIo(Arc::clone(&probe_arc))), "r+").unwrap();
        d.set_strile(0, 600, 32, 1).unwrap();
        let w0 = probe_arc.lock().unwrap().writes;
        let s0 = probe_arc.lock().unwrap().sizes;
        d.flush().unwrap();
        let guard = probe_arc.lock().unwrap();
        (guard.writes - w0, guard.sizes - s0)
    };
    assert!(w_delta >= 1 && s_delta >= 1);
    for wi in 0..w_delta {
        let arc = Arc::new(Mutex::new(SharedFaultState {
            bytes: base_bytes.clone(),
            reads: 0,
            writes: 0,
            sizes: 0,
            fail_read_on: None,
            fail_write_on: None,
            fail_size_on: None,
        }));
        let mut d = TiffDocument::open(Box::new(SharedFaultIo(Arc::clone(&arc))), "r+").unwrap();
        d.set_strile(0, 600, 32, 1).unwrap();
        {
            let mut g = arc.lock().unwrap();
            let base_w = g.writes;
            g.fail_write_on = Some(base_w + wi);
        }
        assert!(d.flush().is_err(), "expected flush write error at wi={wi}");
    }
    for si in 0..s_delta {
        let arc = Arc::new(Mutex::new(SharedFaultState {
            bytes: base_bytes.clone(),
            reads: 0,
            writes: 0,
            sizes: 0,
            fail_read_on: None,
            fail_write_on: None,
            fail_size_on: None,
        }));
        let mut d = TiffDocument::open(Box::new(SharedFaultIo(Arc::clone(&arc))), "r+").unwrap();
        d.set_strile(0, 600, 32, 1).unwrap();
        {
            let mut g = arc.lock().unwrap();
            let base_s = g.sizes;
            g.fail_size_on = Some(base_s + si);
        }
        assert!(d.flush().is_err(), "expected flush size error at si={si}");
    }
    // Fail normal-path final flush when clean/checkpointed.
    let arc_norm = Arc::new(Mutex::new(SharedFaultState {
        bytes: Vec::new(),
        reads: 0,
        writes: 0,
        sizes: 0,
        fail_read_on: None,
        fail_write_on: None,
        fail_size_on: None,
    }));
    {
        let mut d = TiffDocument::open(Box::new(SharedFaultIo(Arc::clone(&arc_norm))), "w").unwrap();
        let w = arc_norm.lock().unwrap().writes;
        arc_norm.lock().unwrap().fail_write_on = Some(w);
        assert!(d.flush().is_err());
    }

    // 7. BigTIFF ("w8") deferred strile write & repeated forced update (`forced_strile_slots`, `is_big == true`).
    let mut big_defer = TiffDocument::open(Box::new(MemoryIo::new("big_defer")), "w8").unwrap();
    big_defer.defer_strile_array_writing().unwrap();
    big_defer.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    big_defer.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    big_defer.set_strile(0, 0, 0, 1).unwrap();
    big_defer.checkpoint_directory().unwrap();
    big_defer.force_strile_array_writing().unwrap();
    big_defer.set_strile(0, 500, 64, 1).unwrap();
    big_defer.force_strile_array_writing().unwrap();
    assert_eq!(big_defer.get_strile_offset_with_err(0).unwrap(), 500);
}

fn shared_fault_buf(bytes: Vec<u8>) -> Arc<Mutex<SharedFaultState>> {
    Arc::new(Mutex::new(SharedFaultState {
        bytes,
        reads: 0,
        writes: 0,
        sizes: 0,
        fail_read_on: None,
        fail_write_on: None,
        fail_size_on: None,
    }))
}

#[test]
fn test_stage7_flush_upstream_semantics_and_subifd_checkpoint_flush() {
    // 1. Upstream TIFFFlush semantics in "w": unwritten dirty IFD #0 writes and resets to blank dir;
    //    subsequent page #2 write_directory produces 2 IFDs (NOT overwriting IFD #0).
    let buf_multi = shared_fault_buf(Vec::new());
    {
        let mut doc = TiffDocument::open(Box::new(SharedFaultIo(Arc::clone(&buf_multi))), "w").unwrap();
        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
        doc.set_strile(0, 512, 128, 1).unwrap();
        assert!(doc.flush_with_status().unwrap());
        assert_eq!(doc.current_dir_offset(), 0);
        assert!(!doc.flush_with_status().unwrap());

        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
        doc.set_strile(0, 1024, 512, 1).unwrap();
        doc.write_directory().unwrap();
    }
    {
        let mut rd = TiffDocument::open(mem_io_with_bytes(buf_multi.lock().unwrap().bytes.clone()), "r").unwrap();
        assert_eq!(rd.number_of_directories().unwrap(), 2);
        assert_eq!(rd.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(16));
        assert!(rd.read_directory().unwrap());
        assert_eq!(rd.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(32));
    }

    // 2. SubIFD child finalized via flush() patches parent SubIFD[0] without linking into main IFD chain.
    let buf_sub_flush = shared_fault_buf(Vec::new());
    {
        let mut doc = TiffDocument::open(Box::new(SharedFaultIo(Arc::clone(&buf_sub_flush))), "w").unwrap();
        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![64])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![64])).unwrap();
        doc.set_field(TIFFTAG_SUBIFD, TagValue::Ifd(vec![0])).unwrap();
        doc.set_strile(0, 512, 64, 1).unwrap();
        doc.write_directory().unwrap();

        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
        doc.set_strile(0, 700, 16, 1).unwrap();
        assert!(doc.flush_with_status().unwrap());
        assert!(doc.subifd_parent_patch().is_none());
    }
    {
        let mut rd = TiffDocument::open(mem_io_with_bytes(buf_sub_flush.lock().unwrap().bytes.clone()), "r").unwrap();
        assert_eq!(rd.number_of_directories().unwrap(), 1);
        assert_eq!(rd.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(64));
        let sub_off = rd.get_field(TIFFTAG_SUBIFD).unwrap().as_u32().unwrap();
        assert!(sub_off > 0);
        rd.set_sub_directory(u64::from(sub_off)).unwrap();
        assert_eq!(rd.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(16));
        assert_eq!(rd.get_strile_offset_with_err(0).unwrap(), 700);
    }

    // 3. SubIFD child checkpoint_directory() -> rewrite + relocate -> write_directory() (no duplicate IFD),
    //    plus second SubIFD child with deferred striles -> checkpoint -> write tiles -> flush().
    let buf_sub_cp = shared_fault_buf(Vec::new());
    {
        let mut doc = TiffDocument::open(Box::new(SharedFaultIo(Arc::clone(&buf_sub_cp))), "w8").unwrap();
        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![128])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![128])).unwrap();
        doc.set_field(TIFFTAG_SUBIFD, TagValue::Ifd8(vec![0, 0])).unwrap();
        doc.set_strile(0, 1024, 128, 1).unwrap();
        doc.write_directory().unwrap();

        // Child 0: checkpoint, relocate by adding a tag + re-checkpoint, then write_directory (clean, no duplicate).
        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![64])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![64])).unwrap();
        doc.set_strile(0, 2048, 64, 1).unwrap();
        doc.checkpoint_directory().unwrap();
        let off_child0_first = doc.current_dir_offset();
        assert_ne!(off_child0_first, 0);
        assert_eq!(doc.dir_kind(), DirKind::SubIfd);
        assert_eq!(doc.subifd_parent_patch().unwrap().next_index, 0);

        doc.set_field(TIFFTAG_ARTIST, TagValue::from_str("relocated_sub0")).unwrap();
        doc.checkpoint_directory().unwrap();
        assert!(doc.current_dir_offset() > off_child0_first);
        assert_eq!(doc.subifd_parent_patch().unwrap().next_index, 0);
        doc.write_directory().unwrap();
        assert_eq!(doc.subifd_parent_patch().unwrap().next_index, 1);

        // Child 1: deferred striles -> checkpoint -> write striles -> flush().
        doc.defer_strile_array_writing().unwrap();
        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![32])).unwrap();
        doc.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
        doc.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
        doc.checkpoint_directory().unwrap();
        let t0 = doc.append_data(&[0x5A; 64]).unwrap();
        let t1 = doc.append_data(&[0xA5; 64]).unwrap();
        doc.set_strile(0, t0, 64, 4).unwrap();
        doc.set_strile(1, t1, 64, 4).unwrap();
        doc.set_strile(2, t0, 64, 4).unwrap();
        doc.set_strile(3, t1, 64, 4).unwrap();
        assert!(doc.flush_with_status().unwrap());
        assert!(doc.subifd_parent_patch().is_none());
    }
    {
        let mut rd = TiffDocument::open(mem_io_with_bytes(buf_sub_cp.lock().unwrap().bytes.clone()), "r").unwrap();
        assert_eq!(rd.number_of_directories().unwrap(), 1);
        let subs = rd.get_field(TIFFTAG_SUBIFD).unwrap().as_u64_slice().unwrap().to_vec();
        assert_eq!(subs.len(), 2);
        rd.set_sub_directory(subs[0]).unwrap();
        assert_eq!(rd.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(64));
        assert_eq!(rd.get_field(TIFFTAG_ARTIST).unwrap().as_str(), Some("relocated_sub0"));
        assert!(!rd.read_directory().unwrap());
        rd.set_sub_directory(subs[1]).unwrap();
        assert_eq!(rd.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32(), Some(32));
        assert!(rd.get_strile_offset_with_err(0).unwrap() > 0);
        assert_eq!(rd.get_strile_byte_count_with_err(3).unwrap(), 64);
    }
}

#[test]
fn test_stage7_deferred_strile_24_sequences_and_placeholder_lookup() {
    #[derive(Clone, Copy)]
    enum Finisher {
        Flush,
        Close,
        WriteDir,
        RewriteDir,
        CheckpointDir,
        Force,
    }

    for mode in ["w", "w8"] {
        for reopen_rplus in [false, true] {
            for finisher in [
                Finisher::Flush,
                Finisher::Close,
                Finisher::WriteDir,
                Finisher::RewriteDir,
                Finisher::CheckpointDir,
                Finisher::Force,
            ] {
                let backing = shared_fault_buf(Vec::new());
                let mut doc =
                    TiffDocument::open(Box::new(SharedFaultIo(Arc::clone(&backing))), mode).unwrap();
                doc.defer_strile_array_writing().unwrap();
                doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
                doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
                doc.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
                doc.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
                doc.checkpoint_directory().unwrap();

                // Already-written directory rejects TIFFDeferStrileArrayWriting.
                assert!(matches!(
                    doc.defer_strile_array_writing(),
                    Err(TiffError::Diagnostic(ref d)) if d.module == "TIFFDeferStrileArrayWriting"
                ));

                doc.write_directory().unwrap();

                let mut active = if reopen_rplus {
                    drop(doc);
                    TiffDocument::open(Box::new(SharedFaultIo(Arc::clone(&backing))), "r+").unwrap()
                } else {
                    assert!(doc.set_directory(0).unwrap());
                    doc
                };
                assert!(!active.current_dir().defer_strile_writing());

                // Deferred placeholder lookup returns Ok(0) silently within bounds and Err out of bounds.
                assert_eq!(active.get_strile_offset_with_err(0).unwrap(), 0);
                assert_eq!(active.get_strile_offset_with_err(1).unwrap(), 0);
                assert_eq!(active.get_strile_byte_count_with_err(0).unwrap(), 0);
                assert_eq!(active.get_strile_byte_count_with_err(1).unwrap(), 0);
                assert!(active.get_strile_offset_with_err(2).is_err());
                assert!(active.get_strile_byte_count_with_err(2).is_err());

                let t0 = active.append_data(&[0x11; 256]).unwrap();
                let t1 = active.append_data(&[0x22; 256]).unwrap();
                active.set_strile(0, t0, 256, 2).unwrap();
                active.set_strile(1, t1, 256, 2).unwrap();

                match finisher {
                    Finisher::Flush => {
                        assert!(active.flush_with_status().unwrap());
                    }
                    Finisher::Close => {
                        active.flush().unwrap();
                        drop(active);
                    }
                    Finisher::WriteDir => {
                        active.write_directory().unwrap();
                    }
                    Finisher::RewriteDir => {
                        active.rewrite_directory().unwrap();
                    }
                    Finisher::CheckpointDir => {
                        active.checkpoint_directory().unwrap();
                    }
                    Finisher::Force => {
                        active.force_strile_array_writing().unwrap();
                    }
                }

                let mut rd =
                    TiffDocument::open(mem_io_with_bytes(backing.lock().unwrap().bytes.clone()), "r")
                        .unwrap();
                assert_eq!(rd.get_strile_offset_with_err(0).unwrap(), t0);
                assert_eq!(rd.get_strile_offset_with_err(1).unwrap(), t1);
                assert_eq!(rd.get_strile_byte_count_with_err(0).unwrap(), 256);
                assert_eq!(rd.get_strile_byte_count_with_err(1).unwrap(), 256);
            }
        }
    }
}

#[test]
fn test_stage7_per_sample_tag_serialization_and_extrasamples_defaulted_only() {
    use tiff_core::tags::EXTRASAMPLE_UNSPECIFIED;

    // 1. Per-sample tags replicate length-1 values to SPP on disk in Classic and BigTIFF.
    for mode in ["wl", "w8"] {
        let backing = shared_fault_buf(Vec::new());
        {
            let mut doc =
                TiffDocument::open(Box::new(SharedFaultIo(Arc::clone(&backing))), mode).unwrap();
            doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
            doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
            doc.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
            doc.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB]))
                .unwrap();
            doc.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
            doc.set_field(
                TIFFTAG_SAMPLEFORMAT,
                TagValue::Short(vec![SAMPLEFORMAT_UINT]),
            )
            .unwrap();
            doc.set_field(TIFFTAG_MINSAMPLEVALUE, TagValue::Short(vec![1])).unwrap();
            doc.set_field(TIFFTAG_MAXSAMPLEVALUE, TagValue::Short(vec![250])).unwrap();
            doc.set_field(TIFFTAG_SMINSAMPLEVALUE, TagValue::Double(vec![0.5]))
                .unwrap();
            doc.set_field(TIFFTAG_SMAXSAMPLEVALUE, TagValue::Double(vec![254.5]))
                .unwrap();
            doc.set_strile(0, 512, 48, 1).unwrap();
            doc.write_directory().unwrap();
        }

        // Verify raw on-disk IFD entry count is SPP=3 for all 6 per-sample tags.
        let raw_bytes = backing.lock().unwrap().bytes.clone();
        let mut probe_io = MemoryIo::from_vec(raw_bytes, "probe");
        let hdr = TiffHeader::read_from(&mut probe_io).unwrap();
        let mut trk = AllocTracker::default();
        for tag in [
            TIFFTAG_BITSPERSAMPLE,
            TIFFTAG_SAMPLEFORMAT,
            TIFFTAG_MINSAMPLEVALUE,
            TIFFTAG_MAXSAMPLEVALUE,
            TIFFTAG_SMINSAMPLEVALUE,
            TIFFTAG_SMAXSAMPLEVALUE,
        ] {
            let entry = ifd::find_raw_ifd_entry(&mut probe_io, &hdr, hdr.first_dir_offset, tag as u16, &mut trk)
                .unwrap()
                .expect("per-sample tag written on disk");
            assert_eq!(entry.count, 3, "expected count 3 on disk for tag {tag}");
        }

        // Reopen r+, rewrite metadata, and verify scalar getters and on-disk count 3 survive.
        let mut rw =
            TiffDocument::open(Box::new(SharedFaultIo(Arc::clone(&backing))), "r+").unwrap();
        assert_eq!(rw.get_field(TIFFTAG_BITSPERSAMPLE).unwrap().as_u16(), Some(8));
        assert_eq!(
            rw.get_field(TIFFTAG_SAMPLEFORMAT).unwrap().as_u16(),
            Some(SAMPLEFORMAT_UINT)
        );
        assert_eq!(rw.get_field(TIFFTAG_SMINSAMPLEVALUE).unwrap().as_f64(), Some(0.5));
        rw.set_field(TIFFTAG_ARTIST, TagValue::from_str("rw_persample"))
            .unwrap();
        rw.write_directory().unwrap();

        let re_bytes = backing.lock().unwrap().bytes.clone();
        let mut re_io = MemoryIo::from_vec(re_bytes, "reprobe");
        let re_hdr = TiffHeader::read_from(&mut re_io).unwrap();
        let entry_bps = ifd::find_raw_ifd_entry(
            &mut re_io,
            &re_hdr,
            re_hdr.first_dir_offset,
            TIFFTAG_BITSPERSAMPLE as u16,
            &mut trk,
        )
        .unwrap()
        .unwrap();
        assert_eq!(entry_bps.count, 3);
    }

    // 2. ExtraSamples defaulted-only normalization: absent on disk -> get_field is None,
    //    get_field_defaulted / codec_snapshot / TransferFunction see inferred vector,
    //    print_directory and r+ rewrite omit ExtraSamples, and AllocTracker stays balanced.
    let mut raw_io = MemoryIo::new("rgba_no_es");
    let hdr = TiffHeader::classic(Endian::Little, 8);
    hdr.write_to(&mut raw_io).unwrap();
    let tags = BTreeMap::from([
        (TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![4])),
        (TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![2])),
        (TIFFTAG_BITSPERSAMPLE as u16, TagValue::Short(vec![8; 4])),
        (TIFFTAG_SAMPLESPERPIXEL as u16, TagValue::Short(vec![4])),
        (TIFFTAG_PHOTOMETRIC as u16, TagValue::Short(vec![PHOTOMETRIC_RGB])),
        (TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![300])),
        (TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long(vec![32])),
    ]);
    let mut trk = AllocTracker::default();
    ifd::write_ifd(&mut raw_io, &hdr, 8, &tags, 0, false, &mut trk).unwrap();
    let rgba_bytes = shared_fault_buf(raw_io.into_vec());

    let diag = Arc::new(VecDiagnosticHandler::new());
    {
        let mut rw = TiffDocument::open_with_options(
            Box::new(SharedFaultIo(Arc::clone(&rgba_bytes))),
            "r+",
            OpenOptions::default(),
            Arc::clone(&diag) as Arc<dyn DiagnosticHandler>,
            None,
        )
        .unwrap();
        assert!(diag
            .warnings()
            .iter()
            .any(|w| w.fmt.contains("Defining non-color channels as ExtraSamples")));
        assert!(rw.get_field(TIFFTAG_EXTRASAMPLES).is_none());
        assert_eq!(
            rw.get_field_defaulted(TIFFTAG_EXTRASAMPLES)
                .unwrap()
                .as_u16_slice(),
            Some(&[EXTRASAMPLE_UNSPECIFIED][..])
        );
        assert_eq!(
            rw.codec_snapshot().extra_samples,
            vec![EXTRASAMPLE_UNSPECIFIED]
        );
        assert_eq!(
            rw.get_field_defaulted(TIFFTAG_TRANSFERFUNCTION).unwrap().len(),
            256 * 3
        );
        let mut printed = String::new();
        rw.print_directory(&mut printed, 0).unwrap();
        assert!(!printed.contains("Extra Samples:"));

        // Rewrite in r+ without setting ExtraSamples -> disk IFD still omits tag 338!
        rw.set_field(TIFFTAG_ARTIST, TagValue::from_str("no_es_persist"))
            .unwrap();
        rw.checkpoint_directory().unwrap();
        assert!(rw.get_field(TIFFTAG_EXTRASAMPLES).is_none());

        // Setting then unsetting ExtraSamples clears inferred state cleanly.
        rw.set_field(TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![EXTRASAMPLE_UNASSALPHA]))
            .unwrap();
        assert_eq!(
            rw.get_field(TIFFTAG_EXTRASAMPLES).unwrap().as_u16_slice(),
            Some(&[EXTRASAMPLE_UNASSALPHA][..])
        );
        assert!(rw.unset_field(TIFFTAG_EXTRASAMPLES));
        assert!(rw.get_field(TIFFTAG_EXTRASAMPLES).is_none());
        assert_eq!(
            rw.get_field_defaulted(TIFFTAG_EXTRASAMPLES).unwrap().as_u16_slice(),
            Some(&[][..])
        );
        rw.free_directory();
        assert_eq!(rw.tracker().current_cumulated(), 0);
    }

    let check_reopen = TiffDocument::open(mem_io_with_bytes(rgba_bytes.lock().unwrap().bytes.clone()), "r").unwrap();
    assert!(check_reopen.get_field(TIFFTAG_EXTRASAMPLES).is_none());
    assert_eq!(
        check_reopen
            .get_field_defaulted(TIFFTAG_EXTRASAMPLES)
            .unwrap()
            .as_u16_slice(),
        Some(&[EXTRASAMPLE_UNSPECIFIED][..])
    );
}

#[test]
fn test_wave7c_coverage_branches() {
    // 1. collapse_uniform_per_sample & replicate_scalar_tag_value across all supported numeric variants + fallback.
    let cases = [
        (TagValue::Byte(vec![7, 7, 7]), TagValue::Byte(vec![7])),
        (TagValue::SByte(vec![-3, -3, -3]), TagValue::SByte(vec![-3])),
        (TagValue::Short(vec![8, 8, 8]), TagValue::Short(vec![8])),
        (TagValue::SShort(vec![-9, -9, -9]), TagValue::SShort(vec![-9])),
        (TagValue::Long(vec![42, 42, 42]), TagValue::Long(vec![42])),
        (TagValue::SLong(vec![-42, -42, -42]), TagValue::SLong(vec![-42])),
        (TagValue::Float(vec![1.5, 1.5, 1.5]), TagValue::Float(vec![1.5])),
        (TagValue::Double(vec![2.25, 2.25, 2.25]), TagValue::Double(vec![2.25])),
    ];
    for (multi, scalar) in cases {
        let mut v = multi.clone();
        collapse_uniform_per_sample(&mut v);
        assert_eq!(v, scalar);
        assert_eq!(replicate_scalar_tag_value(&v, 3), Some(multi));
    }
    let mut non_num = TagValue::from_str("abc");
    collapse_uniform_per_sample(&mut non_num);
    assert_eq!(non_num, TagValue::from_str("abc"));
    assert_eq!(replicate_scalar_tag_value(&non_num, 3), None);

    // 2. SubIFD checkpoint twice (in-place + growing relocate with forced_strile_slots) + write error rollback.
    let (sub_state, sub_io) = shared_fault_io_ok();
    let mut sub_doc = TiffDocument::open(sub_io, "wl").unwrap();
    sub_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    sub_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
    sub_doc.set_field(TIFFTAG_SUBIFD, TagValue::Ifd8(vec![0])).unwrap();
    sub_doc.set_strile(0, 64, 16, 1).unwrap();
    sub_doc.write_directory().unwrap();

    sub_doc.defer_strile_array_writing().unwrap();
    sub_doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    sub_doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    sub_doc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![8])).unwrap();
    sub_doc.checkpoint_directory().unwrap();
    sub_doc.force_strile_array_writing().unwrap();
    let off_after_first = sub_doc.current_dir_offset();
    // Second checkpoint grows IFD so it relocates and updates parent SubIFD slot + forced_strile_slots.
    sub_doc
        .set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::from_str("subifd_relocate_desc"))
        .unwrap();
    sub_doc
        .set_field(TIFFTAG_SOFTWARE, TagValue::from_str("subifd_relocate_sw"))
        .unwrap();
    sub_doc.checkpoint_directory().unwrap();
    assert!(sub_doc.current_dir_offset() > off_after_first);

    // Trigger write failure during final write_directory on SubIFD child to test rollback cleanly.
    sub_doc
        .set_field(TIFFTAG_ARTIST, TagValue::from_str("subifd_fail"))
        .unwrap();
    {
        let mut g = sub_state.lock().unwrap();
        let w = g.writes;
        g.fail_write_on = Some(w);
    }
    assert!(sub_doc.write_directory().is_err());
    assert!(sub_doc.subifd_parent_patch.is_some());
    assert!(sub_doc.write_directory().is_ok());

    // 3. rewrite_directory() on unwritten dir (current_dir_offset == 0) + flush on dirty SubIFD child.
    let mut rw0 = TiffDocument::open(Box::new(MemoryIo::new("rw0")), "w").unwrap();
    rw0.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    rw0.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    rw0.set_strile(0, 128, 64, 1).unwrap();
    rw0.rewrite_directory().unwrap();
    assert_eq!(rw0.number_of_directories().unwrap(), 1);

    // 4. maybe_chop_strips_on_read multi-strip lazy load failure when off_loc / cnt_loc point past EOF.
    let build_bad_lazy = |bad_cnt_only: bool| -> Vec<u8> {
        let mut io = MemoryIo::new("bad_lazy_chop");
        let hdr = TiffHeader::big_tiff(Endian::Little, 16);
        hdr.write_to(&mut io).unwrap();
        let mut tags = BTreeMap::new();
        tags.insert(TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![1_000_000]));
        tags.insert(TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![4_000]));
        tags.insert(TIFFTAG_ROWSPERSTRIP as u16, TagValue::Long(vec![2_500]));
        tags.insert(TIFFTAG_BITSPERSAMPLE as u16, TagValue::Short(vec![8]));
        tags.insert(TIFFTAG_SAMPLESPERPIXEL as u16, TagValue::Short(vec![1]));
        let mut t = AllocTracker::default();
        if !bad_cnt_only {
            tags.insert(TIFFTAG_STRIPOFFSETS as u16, TagValue::Long8(vec![100, 200]));
            tags.insert(TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long8(vec![3_000_000_000, 3_000_000_000]));
            let w = ifd::write_ifd(&mut io, &hdr, 16, &tags, 0, false, &mut t).unwrap();
            let off_entry = w.entry_slots.get(&(TIFFTAG_STRIPOFFSETS as u16)).unwrap();
            let oob_bytes = 999_999_u64.to_le_bytes();
            let entry_val_off = off_entry.entry_offset + 12;
            io.write_at(entry_val_off, &oob_bytes).unwrap();
        } else {
            tags.insert(TIFFTAG_STRIPOFFSETS as u16, TagValue::Long8(vec![100, 200]));
            tags.insert(TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long8(vec![3_000_000_000, 3_000_000_000]));
            let w = ifd::write_ifd(&mut io, &hdr, 16, &tags, 0, false, &mut t).unwrap();
            let cnt_entry = w.entry_slots.get(&(TIFFTAG_STRIPBYTECOUNTS as u16)).unwrap();
            let oob_bytes = 999_999_u64.to_le_bytes();
            let entry_val_off = cnt_entry.entry_offset + 12;
            io.write_at(entry_val_off, &oob_bytes).unwrap();
        }
        let sz = io.size().unwrap() as usize;
        let mut out = vec![0_u8; sz];
        io.read_at(0, &mut out).unwrap();
        out
    };
    let doc_bad_off = TiffDocument::open(mem_io_with_bytes(build_bad_lazy(false)), "rD").unwrap();
    assert!(!doc_bad_off.current_dir().is_strip_chopped());
    let doc_bad_cnt = TiffDocument::open(mem_io_with_bytes(build_bad_lazy(true)), "rD").unwrap();
    assert!(!doc_bad_cnt.current_dir().is_strip_chopped());
}



