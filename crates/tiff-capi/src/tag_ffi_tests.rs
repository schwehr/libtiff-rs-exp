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

//! Comprehensive unit tests for `tag_ffi` and `c_shim/variadic_shim.c`.

use super::*;
use std::ffi::{c_char, c_int, c_long, c_void, CStr, CString};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tiff_codecs::pipeline::TiffPipeline;
use tiff_core::error::TiffResult;
use tiff_core::tags::{
    TiffDataType, COMPRESSION_ADOBE_DEFLATE, COMPRESSION_CCITTFAX3, COMPRESSION_CCITTFAX4,
    COMPRESSION_JPEG, COMPRESSION_LERC, COMPRESSION_LZMA, COMPRESSION_NONE,
    COMPRESSION_PIXARLOG, COMPRESSION_SGILOG, COMPRESSION_WEBP, COMPRESSION_ZSTD,
    EXTRASAMPLE_UNASSALPHA, PHOTOMETRIC_MINISBLACK, PHOTOMETRIC_RGB, PHOTOMETRIC_YCBCR,
    PLANARCONFIG_CONTIG, RESUNIT_INCH, SAMPLEFORMAT_IEEEFP, SAMPLEFORMAT_UINT, TIFFTAG_ARTIST,
    TIFFTAG_BADFAXLINES, TIFFTAG_BITSPERSAMPLE, TIFFTAG_CLEANFAXDATA, TIFFTAG_COLORMAP,
    TIFFTAG_COMPRESSION, TIFFTAG_CONSECUTIVEBADFAXLINES, TIFFTAG_DATATYPE, TIFFTAG_DOTRANGE,
    TIFFTAG_EXTRASAMPLES, TIFFTAG_FAXMODE, TIFFTAG_FILLORDER, TIFFTAG_GRAYRESPONSECURVE,
    TIFFTAG_GROUP3OPTIONS,
    TIFFTAG_GROUP4OPTIONS, TIFFTAG_HALFTONEHINTS, TIFFTAG_IMAGEDESCRIPTION, TIFFTAG_IMAGELENGTH,
    TIFFTAG_IMAGEWIDTH, TIFFTAG_INKNAMES, TIFFTAG_JPEGCOLORMODE, TIFFTAG_JPEGQUALITY,
    TIFFTAG_JPEGTABLES, TIFFTAG_JPEGTABLESMODE, TIFFTAG_LERC_ADD_COMPRESSION,
    TIFFTAG_LERC_MAXZERROR, TIFFTAG_LERC_PARAMETERS, TIFFTAG_LERC_VERSION, TIFFTAG_LZMAPRESET,
    TIFFTAG_MATTEING, TIFFTAG_MAXSAMPLEVALUE, TIFFTAG_MINSAMPLEVALUE, TIFFTAG_NUMBEROFINKS,
    TIFFTAG_ORIENTATION, TIFFTAG_PAGENUMBER, TIFFTAG_PERSAMPLE, TIFFTAG_PHOTOMETRIC,
    TIFFTAG_PIXARLOGDATAFMT, TIFFTAG_PIXARLOGQUALITY, TIFFTAG_PLANARCONFIG, TIFFTAG_PREDICTOR,
    TIFFTAG_PRIMARYCHROMATICITIES, TIFFTAG_REFERENCEBLACKWHITE, TIFFTAG_RESOLUTIONUNIT,
    TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLEFORMAT, TIFFTAG_SAMPLESPERPIXEL, TIFFTAG_SGILOGDATAFMT,
    TIFFTAG_SGILOGENCODE, TIFFTAG_SMAXSAMPLEVALUE, TIFFTAG_SMINSAMPLEVALUE, TIFFTAG_SOFTWARE,
    TIFFTAG_STRIPBYTECOUNTS, TIFFTAG_STRIPOFFSETS, TIFFTAG_SUBFILETYPE, TIFFTAG_SUBIFD,
    TIFFTAG_TILEBYTECOUNTS, TIFFTAG_TILELENGTH, TIFFTAG_TILEOFFSETS, TIFFTAG_TILEWIDTH,
    TIFFTAG_TRANSFERFUNCTION, TIFFTAG_WEBP_LEVEL, TIFFTAG_WEBP_LOSSLESS,
    TIFFTAG_WEBP_LOSSLESS_EXACT, TIFFTAG_WHITEPOINT, TIFFTAG_XPOSITION, TIFFTAG_XRESOLUTION,
    TIFFTAG_YCBCRCOEFFICIENTS, TIFFTAG_YCBCRPOSITIONING, TIFFTAG_YCBCRSUBSAMPLING,
    TIFFTAG_YPOSITION, TIFFTAG_YRESOLUTION, TIFFTAG_ZIPQUALITY, TIFFTAG_ZSTD_LEVEL,
};
use tiff_io::stream::{MemoryIo, TiffIo};

use crate::handle::{
    make_c_doc_tag_extender, ClientProcs, HandleOpenOpts, CTiffFieldInfo, CTiffTagMethods,
};

type VGetSetFn = Option<unsafe extern "C-unwind" fn(*mut TiffHandle, u32, *mut c_void) -> c_int>;
type PrintDirFn = Option<unsafe extern "C-unwind" fn(*mut TiffHandle, *mut c_void, c_long)>;

#[allow(improper_ctypes)]
unsafe extern "C-unwind" {
    fn TIFFSetField(tif: *mut TiffHandle, tag: u32, ...) -> c_int;
    fn TIFFVSetField(tif: *mut TiffHandle, tag: u32, ap: *mut c_void) -> c_int;
    fn TIFFGetField(tif: *mut TiffHandle, tag: u32, ...) -> c_int;
    fn TIFFVGetField(tif: *mut TiffHandle, tag: u32, ap: *mut c_void) -> c_int;
    fn TIFFGetFieldDefaulted(tif: *mut TiffHandle, tag: u32, ...) -> c_int;
    fn TIFFVGetFieldDefaulted(tif: *mut TiffHandle, tag: u32, ap: *mut c_void) -> c_int;
    fn TIFFPrintDirectory(tif: *mut TiffHandle, fd: *mut c_void, flags: c_long);
    fn libtiff_rs_default_vsetfield(tif: *mut TiffHandle, tag: u32, ap: *mut c_void) -> c_int;
    fn libtiff_rs_default_vgetfield(tif: *mut TiffHandle, tag: u32, ap: *mut c_void) -> c_int;
    fn libtiff_rs_default_printdir(tif: *mut TiffHandle, fd: *mut c_void, flags: c_long);
}

unsafe extern "C" {
    fn tmpfile() -> *mut c_void;
    fn rewind(stream: *mut c_void);
    fn fread(ptr: *mut c_void, size: usize, nmemb: usize, stream: *mut c_void) -> usize;
    fn fclose(stream: *mut c_void) -> c_int;
}

fn diag_handler_lock() -> std::sync::MutexGuard<'static, ()> {
    crate::DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
struct SharedMemIo(Arc<Mutex<MemoryIo>>);

impl SharedMemIo {
    fn new(name: &str) -> Self {
        Self(Arc::new(Mutex::new(MemoryIo::new(name))))
    }

    fn bytes(&self) -> Vec<u8> {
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

struct HandleBox {
    ptr: *mut TiffHandle,
}

impl HandleBox {
    fn from_pipeline(pipe: Option<TiffPipeline>, name: &str, mode_int: c_int) -> Self {
        let clientdata = Arc::new(AtomicUsize::new(0));
        let tif_slot = Arc::new(AtomicUsize::new(0));
        let handle = Box::new(TiffHandle::new(
            name,
            mode_int,
            -1,
            clientdata,
            tif_slot.clone(),
            ClientProcs::default(),
            HandleOpenOpts::default(),
            pipe,
        ));
        let ptr = Box::into_raw(handle);
        tif_slot.store(ptr as usize, Ordering::Release);
        Self { ptr }
    }

    fn open_mem(bytes: Vec<u8>, mode: &str) -> Self {
        let io = Box::new(MemoryIo::from_vec(bytes, "test.tif"));
        let pipe = TiffPipeline::open(io, mode).expect("TiffPipeline::open should succeed");
        Self::from_pipeline(Some(pipe), "test.tif", 0)
    }

    fn open_write(mode: &str) -> Self {
        let io = Box::new(MemoryIo::new("write.tif"));
        let pipe = TiffPipeline::open(io, mode).expect("TiffPipeline::open write should succeed");
        Self::from_pipeline(Some(pipe), "write.tif", 2)
    }

    fn empty() -> Self {
        Self::from_pipeline(None, "empty.tif", 0)
    }

    fn as_ptr(&self) -> *mut TiffHandle {
        self.ptr
    }
}

impl Drop for HandleBox {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was uniquely allocated with `Box::into_raw`.
            unsafe { drop(Box::from_raw(self.ptr)) };
        }
    }
}

fn c_str_lit(s: &str) -> CString {
    CString::new(s).expect("CString literal")
}

fn make_field_info(
    tag: u32,
    read_count: i16,
    write_count: i16,
    field_type: TiffDataType,
    ok_to_change: u8,
    pass_count: u8,
    name: &CString,
) -> CTiffFieldInfo {
    CTiffFieldInfo {
        field_tag: tag,
        field_readcount: read_count,
        field_writecount: write_count,
        field_type: field_type.as_u16() as c_int,
        field_bit: 65,
        field_oktochange: ok_to_change,
        field_passcount: pass_count,
        field_name: name.as_ptr().cast_mut(),
    }
}

fn build_written_tiff(tiled: bool, with_unknown_tags: bool, num_strips: u32) -> Vec<u8> {
    let backing = SharedMemIo::new("mem.tif");
    let mut pipe = TiffPipeline::open(Box::new(backing.clone()), "w").unwrap();
    let w = 16_u32;
    let h = if tiled { 16 } else { 8 * num_strips };
    {
        let doc = pipe.doc_mut().unwrap();
        doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w])).unwrap();
        doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h])).unwrap();
        doc.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        doc.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
        doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_NONE]))
            .unwrap();
        doc.set_field(
            TIFFTAG_PHOTOMETRIC,
            TagValue::Short(vec![PHOTOMETRIC_MINISBLACK]),
        )
        .unwrap();
        doc.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_CONTIG]))
            .unwrap();
        if tiled {
            doc.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
            doc.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
        } else {
            doc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![8])).unwrap();
        }
    }
    if tiled {
        let tile = vec![77_u8; 256];
        pipe.write_encoded_tile(0, &tile).unwrap();
    } else {
        let strip = vec![55_u8; 16 * 8];
        for s in 0..num_strips {
            pipe.write_encoded_strip(s, &strip).unwrap();
        }
    }
    if with_unknown_tags {
        let doc = pipe.doc_mut().unwrap();
        let n1 = c_str_lit("AnonLongTag");
        let n2 = c_str_lit("AnonAsciiTag");
        let raw_infos = [
            make_field_info(65010, 2, 2, TiffDataType::Long, 1, 0, &n1),
            make_field_info(65011, -1, -1, TiffDataType::Ascii, 1, 0, &n2),
        ];
        // SAFETY: Valid test `CTiffFieldInfo` entries.
        let fis: Vec<FieldInfo> = raw_infos
            .iter()
            .map(|r| unsafe { r.to_field_info() }.unwrap())
            .collect();
        doc.merge_field_info(&fis).unwrap();
        doc.set_field(65010, TagValue::Long(vec![111, 222])).unwrap();
        doc.set_field(65011, TagValue::Ascii(b"anon-str\0".to_vec()))
            .unwrap();
    }
    pipe.write_directory().unwrap();
    drop(pipe);
    backing.bytes()
}

#[test]
fn test_null_guards_and_empty_handle() {
    let _dg = diag_handler_lock();
    let empty = HandleBox::empty();
    let ep = empty.as_ptr();

    // SAFETY: Tests null-safety and empty-handle paths of C ABI entry points.
    unsafe {
        assert!(TIFFAccessTagMethods(null_mut()).is_null());
        assert!(!TIFFAccessTagMethods(ep).is_null());

        assert_eq!(TIFFUnsetField(null_mut(), TIFFTAG_IMAGEWIDTH), 0);
        assert_eq!(TIFFUnsetField(ep, TIFFTAG_IMAGEWIDTH), 0);

        assert_eq!(TIFFGetTagListCount(null_mut()), 0);
        assert_eq!(TIFFGetTagListCount(ep), 0);
        assert_eq!(TIFFGetTagListEntry(null_mut(), 0), u32::MAX);
        assert_eq!(TIFFGetTagListEntry(ep, -1), u32::MAX);
        assert_eq!(TIFFGetTagListEntry(ep, 0), u32::MAX);

        assert_eq!(TIFFMergeFieldInfo(null_mut(), null(), 0), -1);
        assert_eq!(TIFFMergeFieldInfo(ep, null(), 0), 0);
        assert_eq!(TIFFMergeFieldInfo(ep, null(), 1), -1);

        assert!(TIFFFindField(null_mut(), TIFFTAG_IMAGEWIDTH, 0).is_null());
        assert!(TIFFFindField(ep, TIFFTAG_IMAGEWIDTH, -1).is_null());
        assert!(TIFFFindField(ep, TIFFTAG_IMAGEWIDTH, 99999).is_null());
        assert!(TIFFFindField(ep, TIFFTAG_IMAGEWIDTH, 9999).is_null());
        assert!(TIFFFindField(ep, TIFFTAG_IMAGEWIDTH, 0).is_null());

        assert!(TIFFFieldWithTag(null_mut(), TIFFTAG_IMAGEWIDTH).is_null());
        assert!(TIFFFieldWithTag(ep, 99998).is_null());

        let fname = c_str_lit("ImageWidth");
        assert!(TIFFFieldWithName(null_mut(), fname.as_ptr()).is_null());
        assert!(TIFFFieldWithName(ep, null()).is_null());
        assert!(TIFFFieldWithName(ep, fname.as_ptr()).is_null());

        assert_eq!(TIFFFieldTag(null()), 0);
        assert!(TIFFFieldName(null()).is_null());
        assert_eq!(TIFFFieldDataType(null()), 0);
        assert_eq!(TIFFFieldPassCount(null()), 0);
        assert_eq!(TIFFFieldReadCount(null()), 0);
        assert_eq!(TIFFFieldWriteCount(null()), 0);
        assert_eq!(TIFFFieldSetGetSize(null()), 0);
        assert_eq!(TIFFFieldSetGetCountSize(null()), 0);
        assert_eq!(TIFFFieldIsAnonymous(null()), 0);

        assert_eq!(TIFFDataWidth(-1), 0);
        assert_eq!(TIFFDataWidth(0), 1);
        assert_eq!(TIFFDataWidth(999), 0);

        let n_bad = c_str_lit("BadEmptyMerge");
        let bad_fi = make_field_info(65499, 1, 1, TiffDataType::Long, 1, 0, &n_bad);
        assert_eq!(TIFFMergeFieldInfo(ep, &bad_fi, 1), -1);

        let mut plan = LibtiffRsFieldPlan::default();
        assert_eq!(libtiff_rs_plan_set_field(null_mut(), 0, &mut plan), 0);
        assert_eq!(libtiff_rs_plan_set_field(ep, 0, null_mut()), 0);
        assert_eq!(libtiff_rs_plan_set_field(ep, 0, &mut plan), 0);

        let mut av = LibtiffRsArgValue::default();
        assert_eq!(libtiff_rs_exec_set_field(null_mut(), 0, &av), 0);
        assert_eq!(libtiff_rs_exec_set_field(ep, 0, &av), 0);
        assert_eq!(libtiff_rs_exec_get_field(null_mut(), 0, 0, &mut av), 0);
        assert_eq!(libtiff_rs_exec_get_field(ep, 0, 0, null_mut()), 0);
        assert_eq!(libtiff_rs_exec_get_field(ep, 0, 0, &mut av), 0);

        let h_tmp = HandleBox::open_write("w");
        let tp = h_tmp.as_ptr();
        assert_eq!(libtiff_rs_exec_set_field(tp, TIFFTAG_IMAGEWIDTH, null()), 0);
        assert_eq!(libtiff_rs_exec_set_field(tp, TIFFTAG_IMAGEWIDTH, &av), 0);
        av.kind = LRS_ARG_U64;
        assert_eq!(libtiff_rs_exec_set_field(tp, 65999, &av), 0);
        av.kind = LRS_ARG_I64;
        assert_eq!(libtiff_rs_exec_set_field(tp, 65999, &av), 0);
        av.kind = LRS_ARG_FLOAT;
        assert_eq!(libtiff_rs_exec_set_field(tp, 65999, &av), 0);
        av.kind = LRS_ARG_C0_ARRAY;
        assert_eq!(libtiff_rs_exec_set_field(tp, 65999, &av), 0);
        av.kind = LRS_ARG_SAMPLE_EXTREME_ARRAY;
        assert_eq!(libtiff_rs_exec_set_field(tp, TIFFTAG_SMINSAMPLEVALUE, &av), 0);
        assert_eq!(
            libtiff_rs_exec_get_field(tp, TIFFTAG_DATATYPE, 0, &mut av),
            0
        );
        assert_eq!(
            libtiff_rs_exec_get_field(tp, TIFFTAG_TRANSFERFUNCTION, 0, &mut av),
            0
        );
        assert_eq!(
            libtiff_rs_exec_get_field(tp, TIFFTAG_STRIPOFFSETS, 0, &mut av),
            0
        );
        assert_eq!(libtiff_rs_exec_get_field(tp, 65999, 0, &mut av), 0);

        assert_eq!(
            libtiff_rs_format_printdir(null_mut(), 0, null_mut(), null_mut()),
            0
        );
        assert_eq!(libtiff_rs_format_printdir(ep, 0, null_mut(), null_mut()), 0);
        let mut pbuf: *mut c_char = null_mut();
        let mut plen: usize = 0;
        assert_eq!(libtiff_rs_format_printdir(ep, 0, &mut pbuf, &mut plen), 0);
        libtiff_rs_free_printdir_buf(null_mut(), 0);

        let mut d = 0_u32;
        assert_eq!(TIFFVSetField(null_mut(), TIFFTAG_IMAGEWIDTH, null_mut()), 0);
        assert_eq!(TIFFVGetField(null_mut(), TIFFTAG_IMAGEWIDTH, null_mut()), 0);
        assert_eq!(TIFFVGetFieldDefaulted(null_mut(), TIFFTAG_IMAGEWIDTH, null_mut()), 0);
        assert_eq!(TIFFSetField(null_mut(), TIFFTAG_IMAGEWIDTH, 1_u32), 0);
        assert_eq!(TIFFGetField(null_mut(), TIFFTAG_IMAGEWIDTH, &mut d), 0);
        assert_eq!(TIFFGetFieldDefaulted(null_mut(), TIFFTAG_IMAGEWIDTH, &mut d), 0);
        TIFFPrintDirectory(null_mut(), null_mut(), 0);

        assert_eq!(_TIFFRewriteField(null_mut(), 0, 4, 1, null_mut()), 0);
        assert_eq!(_TIFFRewriteField(ep, 256, 4, -1, null_mut()), 0);
        assert_eq!(_TIFFRewriteField(ep, 256, 0, 1, null_mut()), 0);
        assert_eq!(_TIFFRewriteField(ep, 256, 999, 1, null_mut()), 0);
        assert_eq!(_TIFFRewriteField(ep, 256, 4, 1, null_mut()), 0);
        let mut one = 1_u32;
        assert_eq!(
            _TIFFRewriteField(ep, 256, 4, 1, (&mut one as *mut u32).cast::<c_void>()),
            0
        );
    }
}

#[test]
fn test_scalar_tags_c_variadic_promotions_and_custom_scalars() {
    let _dg = diag_handler_lock();
    let h = HandleBox::open_write("w8");
    let tif = h.as_ptr();

    let n_u8 = c_str_lit("CustomU8");
    let n_i8 = c_str_lit("CustomI8");
    let n_i16 = c_str_lit("CustomI16");
    let n_i32 = c_str_lit("CustomI32");
    let n_u64 = c_str_lit("CustomU64");
    let n_i64 = c_str_lit("CustomI64");
    let n_f32 = c_str_lit("CustomF32");
    let n_f64 = c_str_lit("CustomF64");
    let n_srat = c_str_lit("CustomSRational");
    let n_ifd = c_str_lit("CustomIfd");
    let n_ifd8 = c_str_lit("CustomIfd8");

    let custom_infos = [
        make_field_info(65100, 1, 1, TiffDataType::Byte, 1, 0, &n_u8),
        make_field_info(65101, 1, 1, TiffDataType::Sbyte, 1, 0, &n_i8),
        make_field_info(65102, 1, 1, TiffDataType::Sshort, 1, 0, &n_i16),
        make_field_info(65103, 1, 1, TiffDataType::Slong, 1, 0, &n_i32),
        make_field_info(65104, 1, 1, TiffDataType::Long8, 1, 0, &n_u64),
        make_field_info(65105, 1, 1, TiffDataType::Slong8, 1, 0, &n_i64),
        make_field_info(65106, 1, 1, TiffDataType::Float, 1, 0, &n_f32),
        make_field_info(65107, 1, 1, TiffDataType::Double, 1, 0, &n_f64),
        make_field_info(65108, 1, 1, TiffDataType::Srational, 1, 0, &n_srat),
        make_field_info(65109, 1, 1, TiffDataType::Ifd, 1, 0, &n_ifd),
        make_field_info(65110, 1, 1, TiffDataType::Ifd8, 1, 0, &n_ifd8),
    ];

    // SAFETY: `tif` is a live handle and all stack pointers/strings remain valid for each call.
    unsafe {
        assert_eq!(
            TIFFMergeFieldInfo(tif, custom_infos.as_ptr(), custom_infos.len() as u32),
            0
        );

        // Standard scalar tags with C vararg promotions (u16 -> int, f32 -> double).
        assert_eq!(TIFFSetField(tif, TIFFTAG_IMAGEWIDTH, 640_u32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_IMAGELENGTH, 480_u32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, 8_i32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, 3_i32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_NONE)), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_PHOTOMETRIC, c_int::from(PHOTOMETRIC_RGB)), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_PLANARCONFIG, c_int::from(PLANARCONFIG_CONTIG)), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_ROWSPERSTRIP, 16_u32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_FILLORDER, 1_i32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_ORIENTATION, 1_i32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_RESOLUTIONUNIT, c_int::from(RESUNIT_INCH)), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_XRESOLUTION, 300.0_f64), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_YRESOLUTION, 150.5_f64), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_XPOSITION, 0.25_f64), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_YPOSITION, 0.0_f64), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_MINSAMPLEVALUE, 10_i32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_MAXSAMPLEVALUE, 240_i32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_SAMPLEFORMAT, c_int::from(SAMPLEFORMAT_UINT)), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_SUBFILETYPE, 2_u32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_YCBCRPOSITIONING, 2_i32), 1);

        let desc = c_str_lit("Stage6 Wave 6B TIFF");
        let sw = c_str_lit("libtiff-rs");
        assert_eq!(TIFFSetField(tif, TIFFTAG_IMAGEDESCRIPTION, desc.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_SOFTWARE, sw.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_ARTIST, c_str_lit("Alice").as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_ARTIST, null::<c_char>()), 1);
        let mut artist: *const c_char = null();
        assert_eq!(TIFFGetField(tif, TIFFTAG_ARTIST, &mut artist), 0);

        let mut got_w = 0_u32;
        let mut got_bps = 0_u16;
        let mut got_xres = 0.0_f32;
        let mut got_yres = 0.0_f32;
        let mut got_xpos = 0.0_f32;
        let mut got_ypos = 1.0_f32;
        let mut got_desc: *const c_char = null();
        assert_eq!(TIFFGetField(tif, TIFFTAG_IMAGEWIDTH, &mut got_w), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_BITSPERSAMPLE, &mut got_bps), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_XRESOLUTION, &mut got_xres), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_YRESOLUTION, &mut got_yres), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_XPOSITION, &mut got_xpos), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_YPOSITION, &mut got_ypos), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_IMAGEDESCRIPTION, &mut got_desc), 1);
        assert_eq!(got_w, 640);
        assert_eq!(got_bps, 8);
        assert!((got_xres - 300.0).abs() < 1e-4);
        assert!((got_yres - 150.5).abs() < 1e-4);
        assert!((got_xpos - 0.25).abs() < 1e-4);
        assert_eq!(got_ypos, 0.0);
        assert_eq!(CStr::from_ptr(got_desc).to_str().unwrap(), "Stage6 Wave 6B TIFF");

        // Custom scalar types exercising all integer/float C promotion conventions.
        assert_eq!(TIFFSetField(tif, 65100, 0xAB_i32), 1);
        assert_eq!(TIFFSetField(tif, 65101, -42_i32), 1);
        assert_eq!(TIFFSetField(tif, 65102, -1234_i32), 1);
        assert_eq!(TIFFSetField(tif, 65103, -123_456_i32), 1);
        assert_eq!(TIFFSetField(tif, 65104, 0x1_0000_0005_u64), 1);
        assert_eq!(TIFFSetField(tif, 65105, -0x1_0000_0007_i64), 1);
        assert_eq!(TIFFSetField(tif, 65106, 3.25_f64), 1);
        assert_eq!(TIFFSetField(tif, 65107, -9.875_f64), 1);
        assert_eq!(TIFFSetField(tif, 65108, -2.5_f64), 1);
        assert_eq!(TIFFSetField(tif, 65109, 4096_u64), 1);
        assert_eq!(TIFFSetField(tif, 65110, 8192_u64), 1);

        let mut u8v = 0_u8;
        let mut i8v = 0_i8;
        let mut i16v = 0_i16;
        let mut i32v = 0_i32;
        let mut u64v = 0_u64;
        let mut i64v = 0_i64;
        let mut f32v = 0.0_f32;
        let mut f64v = 0.0_f64;
        let mut sratv = 0.0_f32;
        let mut ifdv = 0_u64;
        let mut ifd8v = 0_u64;
        assert_eq!(TIFFGetField(tif, 65100, &mut u8v), 1);
        assert_eq!(TIFFGetField(tif, 65101, &mut i8v), 1);
        assert_eq!(TIFFGetField(tif, 65102, &mut i16v), 1);
        assert_eq!(TIFFGetField(tif, 65103, &mut i32v), 1);
        assert_eq!(TIFFGetField(tif, 65104, &mut u64v), 1);
        assert_eq!(TIFFGetField(tif, 65105, &mut i64v), 1);
        assert_eq!(TIFFGetField(tif, 65106, &mut f32v), 1);
        assert_eq!(TIFFGetField(tif, 65107, &mut f64v), 1);
        assert_eq!(TIFFGetField(tif, 65108, &mut sratv), 1);
        assert_eq!(TIFFGetField(tif, 65109, &mut ifdv), 1);
        assert_eq!(TIFFGetField(tif, 65110, &mut ifd8v), 1);
        assert_eq!(u8v, 0xAB);
        assert_eq!(i8v, -42);
        assert_eq!(i16v, -1234);
        assert_eq!(i32v, -123_456);
        assert_eq!(u64v, 0x1_0000_0005);
        assert_eq!(i64v, -0x1_0000_0007);
        assert!((f32v - 3.25).abs() < 1e-6);
        assert!((f64v + 9.875).abs() < 1e-12);
        assert!((sratv + 2.5).abs() < 1e-5);
        assert_eq!(ifdv, 4096);
        assert_eq!(ifd8v, 8192);

        // Overflow checks & unknown tag error return 0.
        let exec_u = |tag, u| {
            let av = LibtiffRsArgValue {
                kind: LRS_ARG_U64,
                u64_val: u,
                ..Default::default()
            };
            libtiff_rs_exec_set_field(tif, tag, &av)
        };
        let exec_i = |tag, i| {
            let av = LibtiffRsArgValue {
                kind: LRS_ARG_I64,
                i64_val: i,
                ..Default::default()
            };
            libtiff_rs_exec_set_field(tif, tag, &av)
        };
        assert_eq!(exec_u(65100, 300), 0);
        assert_eq!(exec_u(TIFFTAG_BITSPERSAMPLE, 70_000), 0);
        assert_eq!(exec_u(TIFFTAG_IMAGEWIDTH, u64::MAX), 0);
        assert_eq!(exec_u(65109, u64::MAX), 0);
        assert_eq!(exec_i(65101, 200), 0);
        assert_eq!(exec_i(65102, 40_000), 0);
        assert_eq!(exec_i(65103, i64::MAX), 0);
        assert_eq!(TIFFSetField(tif, 65500, 1_i32), 0);
    }

    // Defaulted getters on fresh handle.
    let h2 = HandleBox::open_write("w");
    let t2 = h2.as_ptr();
    // SAFETY: `t2` is a valid live handle and out-pointers are properly aligned on stack.
    unsafe {
        let mut unit = 0_u16;
        let mut comp = 0_u16;
        let mut fill = 0_u16;
        assert_eq!(TIFFGetField(t2, TIFFTAG_RESOLUTIONUNIT, &mut unit), 0);
        assert_eq!(TIFFGetFieldDefaulted(t2, TIFFTAG_RESOLUTIONUNIT, &mut unit), 1);
        assert_eq!(TIFFGetFieldDefaulted(t2, TIFFTAG_COMPRESSION, &mut comp), 1);
        assert_eq!(TIFFGetFieldDefaulted(t2, TIFFTAG_FILLORDER, &mut fill), 1);
        assert_eq!(unit, RESUNIT_INCH);
        assert_eq!(comp, COMPRESSION_NONE);
        assert_eq!(fill, 1);
    }
}

#[test]
fn test_multi_arg_and_special_tags() {
    let _dg = diag_handler_lock();
    let h = HandleBox::open_write("w");
    let tif = h.as_ptr();

    // SAFETY: `tif` is a valid live handle and all buffers/out-pointers match tag conventions.
    unsafe {
        assert_eq!(TIFFSetField(tif, TIFFTAG_IMAGEWIDTH, 8_u32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_IMAGELENGTH, 8_u32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, 8_i32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, 3_i32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_PHOTOMETRIC, c_int::from(PHOTOMETRIC_RGB)), 1);

        // 2-arg u16 pairs.
        assert_eq!(TIFFSetField(tif, TIFFTAG_PAGENUMBER, 2_i32, 5_i32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_HALFTONEHINTS, 10_i32, 200_i32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_YCBCRSUBSAMPLING, 2_i32, 2_i32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_DOTRANGE, 5_i32, 250_i32), 1);

        let (mut p0, mut p1) = (0_u16, 0_u16);
        let (mut h0, mut h1) = (0_u16, 0_u16);
        let (mut s0, mut s1) = (0_u16, 0_u16);
        let (mut d0, mut d1) = (0_u16, 0_u16);
        assert_eq!(TIFFGetField(tif, TIFFTAG_PAGENUMBER, &mut p0, &mut p1), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_HALFTONEHINTS, &mut h0, &mut h1), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_YCBCRSUBSAMPLING, &mut s0, &mut s1), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_DOTRANGE, &mut d0, &mut d1), 1);
        assert_eq!((p0, p1), (2, 5));
        assert_eq!((h0, h1), (10, 200));
        assert_eq!((s0, s1), (2, 2));
        assert_eq!((d0, d1), (5, 250));

        // ColorMap (3x 256 u16).
        let r_cmap: Vec<u16> = (0..256_u16).map(|i| i * 257).collect();
        let g_cmap: Vec<u16> = (0..256_u16).map(|i| 65535 - i * 257).collect();
        let b_cmap: Vec<u16> = (0..256_u16).map(|i| i * 100).collect();
        assert_eq!(
            TIFFSetField(tif, TIFFTAG_COLORMAP, r_cmap.as_ptr(), g_cmap.as_ptr(), b_cmap.as_ptr()),
            1
        );
        let (mut gr, mut gg, mut gb): (*const u16, *const u16, *const u16) = (null(), null(), null());
        assert_eq!(TIFFGetField(tif, TIFFTAG_COLORMAP, &mut gr, &mut gg, &mut gb), 1);
        assert_eq!(std::slice::from_raw_parts(gr, 256), &r_cmap[..]);
        assert_eq!(std::slice::from_raw_parts(gg, 256), &g_cmap[..]);
        assert_eq!(std::slice::from_raw_parts(gb, 256), &b_cmap[..]);
        assert_eq!(
            TIFFSetField(tif, TIFFTAG_COLORMAP, null::<u16>(), g_cmap.as_ptr(), b_cmap.as_ptr()),
            0
        );

        // TransferFunction 3-channel RGB.
        assert_eq!(
            TIFFSetField(
                tif,
                TIFFTAG_TRANSFERFUNCTION,
                r_cmap.as_ptr(),
                g_cmap.as_ptr(),
                b_cmap.as_ptr()
            ),
            1
        );
        let (mut tr, mut tg, mut tb): (*const u16, *const u16, *const u16) = (null(), null(), null());
        assert_eq!(TIFFGetField(tif, TIFFTAG_TRANSFERFUNCTION, &mut tr, &mut tg, &mut tb), 1);
        assert_eq!(std::slice::from_raw_parts(tr, 256), &r_cmap[..]);
        assert_eq!(std::slice::from_raw_parts(tg, 256), &g_cmap[..]);
        assert_eq!(std::slice::from_raw_parts(tb, 256), &b_cmap[..]);
        assert_eq!(
            TIFFSetField(tif, TIFFTAG_TRANSFERFUNCTION, r_cmap.as_ptr(), null::<u16>(), b_cmap.as_ptr()),
            0
        );

        // ExtraSamples & SubIFD.
        let extra = [EXTRASAMPLE_UNASSALPHA];
        assert_eq!(TIFFSetField(tif, TIFFTAG_EXTRASAMPLES, 1_i32, extra.as_ptr()), 1);
        let mut ex_cnt = 0_u16;
        let mut ex_ptr: *const u16 = null();
        assert_eq!(TIFFGetField(tif, TIFFTAG_EXTRASAMPLES, &mut ex_cnt, &mut ex_ptr), 1);
        assert_eq!(ex_cnt, 1);
        assert_eq!(*ex_ptr, EXTRASAMPLE_UNASSALPHA);

        let subifds = [4096_u64, 8192_u64];
        assert_eq!(TIFFSetField(tif, TIFFTAG_SUBIFD, 2_i32, subifds.as_ptr()), 1);
        let mut sub_cnt = 0_u16;
        let mut sub_ptr: *const u64 = null();
        assert_eq!(TIFFGetField(tif, TIFFTAG_SUBIFD, &mut sub_cnt, &mut sub_ptr), 1);
        assert_eq!(sub_cnt, 2);
        assert_eq!(std::slice::from_raw_parts(sub_ptr, 2), &subifds);

        // InkNames + NumberOfInks.
        let inks = b"Cyan\0Magenta\0Yellow\0Black\0";
        assert_eq!(
            TIFFSetField(tif, TIFFTAG_INKNAMES, inks.len() as c_int, inks.as_ptr()),
            1
        );
        let mut got_inks: *const c_char = null();
        let mut got_ninks = 0_u16;
        assert_eq!(TIFFGetField(tif, TIFFTAG_INKNAMES, &mut got_inks), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_NUMBEROFINKS, &mut got_ninks), 1);
        assert_eq!(got_ninks, 4);
        assert_eq!(std::slice::from_raw_parts(got_inks.cast::<u8>(), inks.len()), inks);
        assert_eq!(TIFFSetField(tif, TIFFTAG_INKNAMES, 0_i32, inks.as_ptr()), 0);
        assert_eq!(TIFFSetField(tif, TIFFTAG_INKNAMES, 4_i32, b"Cyan".as_ptr()), 0);

        // SMinSampleValue / SMaxSampleValue with PERSAMPLE off & on.
        assert_eq!(TIFFSetField(tif, TIFFTAG_SMINSAMPLEVALUE, 1.5_f64), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_SMAXSAMPLEVALUE, 250.5_f64), 1);
        let mut min_s = 0.0_f64;
        let mut max_s = 0.0_f64;
        assert_eq!(TIFFGetField(tif, TIFFTAG_SMINSAMPLEVALUE, &mut min_s), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_SMAXSAMPLEVALUE, &mut max_s), 1);
        assert_eq!(min_s, 1.5);
        assert_eq!(max_s, 250.5);

        let mut ps_val = 99_i32;
        assert_eq!(TIFFSetField(tif, TIFFTAG_PERSAMPLE, 1_i32), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_PERSAMPLE, &mut ps_val), 0);
        assert_eq!(ps_val, 99);
        let mins = [1.0_f64, 2.0, 3.0];
        let maxs = [200.0_f64, 255.0, 210.0];
        assert_eq!(TIFFSetField(tif, TIFFTAG_SMINSAMPLEVALUE, mins.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_SMAXSAMPLEVALUE, maxs.as_ptr()), 1);
        let mut min_ptr: *const f64 = null();
        let mut max_ptr: *const f64 = null();
        assert_eq!(TIFFGetField(tif, TIFFTAG_SMINSAMPLEVALUE, &mut min_ptr), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_SMAXSAMPLEVALUE, &mut max_ptr), 1);
        assert_eq!(std::slice::from_raw_parts(min_ptr, 3), &mins);
        assert_eq!(std::slice::from_raw_parts(max_ptr, 3), &maxs);

        assert_eq!(TIFFSetField(tif, TIFFTAG_PERSAMPLE, 0_i32), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_SMINSAMPLEVALUE, &mut min_s), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_SMAXSAMPLEVALUE, &mut max_s), 1);
        assert_eq!(min_s, 1.0);
        assert_eq!(max_s, 255.0);

        // C0 float rational arrays.
        let wp = [0.3127_f32, 0.3290_f32];
        let pc = [0.64_f32, 0.33, 0.30, 0.60, 0.15, 0.06];
        let ycc = [0.299_f32, 0.587, 0.114];
        let rbw = [0.0_f32, 255.0, 128.0, 255.0, 128.0, 255.0];
        assert_eq!(TIFFSetField(tif, TIFFTAG_WHITEPOINT, wp.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_PRIMARYCHROMATICITIES, pc.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_YCBCRCOEFFICIENTS, ycc.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_REFERENCEBLACKWHITE, rbw.as_ptr()), 1);

        let mut wp_out: *const f32 = null();
        let mut pc_out: *const f32 = null();
        let mut ycc_out: *const f32 = null();
        let mut rbw_out: *const f32 = null();
        assert_eq!(TIFFGetField(tif, TIFFTAG_WHITEPOINT, &mut wp_out), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_PRIMARYCHROMATICITIES, &mut pc_out), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_YCBCRCOEFFICIENTS, &mut ycc_out), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_REFERENCEBLACKWHITE, &mut rbw_out), 1);
        assert!((*wp_out - 0.3127).abs() < 1e-4);
        assert!((*pc_out.add(5) - 0.06).abs() < 1e-4);
        assert!((*ycc_out.add(1) - 0.587).abs() < 1e-4);
        assert!((*rbw_out.add(1) - 255.0).abs() < 1e-4);

        // Matteing and DataType synthetic mappings.
        assert_eq!(TIFFSetField(tif, TIFFTAG_MATTEING, 1_i32), 1);
        let mut mat = 0_u16;
        assert_eq!(TIFFGetField(tif, TIFFTAG_MATTEING, &mut mat), 1);
        assert_eq!(mat, 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_MATTEING, 0_i32), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_MATTEING, &mut mat), 0);
        assert_eq!(TIFFGetFieldDefaulted(tif, TIFFTAG_MATTEING, &mut mat), 1);
        assert_eq!(mat, 0);

        assert_eq!(TIFFSetField(tif, TIFFTAG_DATATYPE, 3_i32), 1);
        let mut dt = 99_u16;
        let mut sf = 0_u16;
        assert_eq!(TIFFGetField(tif, TIFFTAG_DATATYPE, &mut dt), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_SAMPLEFORMAT, &mut sf), 1);
        assert_eq!(dt, 3);
        assert_eq!(sf, SAMPLEFORMAT_IEEEFP);
        assert_eq!(TIFFSetField(tif, TIFFTAG_DATATYPE, 1_i32), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_DATATYPE, &mut dt), 1);
        assert_eq!(dt, 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_DATATYPE, 2_i32), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_DATATYPE, &mut dt), 1);
        assert_eq!(dt, 2);
        assert_eq!(TIFFSetField(tif, TIFFTAG_DATATYPE, 0_i32), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_DATATYPE, &mut dt), 1);
        assert_eq!(dt, 0);
        assert_eq!(TIFFSetField(tif, TIFFTAG_DATATYPE, 77_i32), 0);
    }

    // 1-channel TransferFunction & defaulted paths.
    let h1 = HandleBox::open_write("w");
    let t1 = h1.as_ptr();
    // SAFETY: `t1` and `trgb` are live handles with stack out-pointers matching tag signatures.
    unsafe {
        assert_eq!(TIFFSetField(t1, TIFFTAG_BITSPERSAMPLE, 4_i32), 1);
        assert_eq!(TIFFSetField(t1, TIFFTAG_SAMPLESPERPIXEL, 1_i32), 1);
        let mut def_tf: *const u16 = null();
        assert_eq!(TIFFGetFieldDefaulted(t1, TIFFTAG_TRANSFERFUNCTION, &mut def_tf), 1);
        assert!(!def_tf.is_null());

        let tf16: Vec<u16> = (0..16_u16).map(|i| i * 4096).collect();
        assert_eq!(TIFFSetField(t1, TIFFTAG_TRANSFERFUNCTION, tf16.as_ptr()), 1);
        let mut r0: *const u16 = null();
        // Grayscale (spp - extra == 1) takes ONLY 1 out-pointer in upstream/variadic shim (P0 #1).
        assert_eq!(TIFFGetField(t1, TIFFTAG_TRANSFERFUNCTION, &mut r0), 1);
        assert_eq!(std::slice::from_raw_parts(r0, 16), &tf16[..]);

        let h_rgb = HandleBox::open_write("w");
        let trgb = h_rgb.as_ptr();
        assert_eq!(TIFFSetField(trgb, TIFFTAG_BITSPERSAMPLE, 8_i32), 1);
        assert_eq!(TIFFSetField(trgb, TIFFTAG_SAMPLESPERPIXEL, 3_i32), 1);
        assert_eq!(
            TIFFSetField(trgb, TIFFTAG_PHOTOMETRIC, c_int::from(PHOTOMETRIC_YCBCR)),
            1
        );
        let (mut d0, mut d1, mut d2): (*const u16, *const u16, *const u16) =
            (null(), null(), null());
        assert_eq!(
            TIFFGetFieldDefaulted(trgb, TIFFTAG_TRANSFERFUNCTION, &mut d0, &mut d1, &mut d2),
            1
        );
        assert!(!d0.is_null());
        assert!(!d1.is_null());
        assert!(!d2.is_null());
        let mut ycc_def: *const f32 = null();
        let mut rbw_def: *const f32 = null();
        let mut dt_def = 99_u16;
        assert_eq!(TIFFGetFieldDefaulted(trgb, TIFFTAG_YCBCRCOEFFICIENTS, &mut ycc_def), 1);
        assert_eq!(TIFFGetFieldDefaulted(trgb, TIFFTAG_REFERENCEBLACKWHITE, &mut rbw_def), 1);
        assert_eq!(TIFFGetFieldDefaulted(trgb, TIFFTAG_DATATYPE, &mut dt_def), 1);
        assert_eq!(dt_def, 0);

        assert_eq!(TIFFSetField(trgb, TIFFTAG_BITSPERSAMPLE, 32_i32), 1);
        assert_eq!(TIFFSetField(trgb, TIFFTAG_COLORMAP, d0, d1, d2), 0);
        assert_eq!(TIFFSetField(trgb, TIFFTAG_TRANSFERFUNCTION, d0, d1, d2), 0);
    }
}

#[test]
fn test_custom_merge_extender_and_field_accessors() {
    let _guard = diag_handler_lock();

    static EXTENDER_CALLED: AtomicBool = AtomicBool::new(false);
    static EXTENDER_MERGE_RC: AtomicBool = AtomicBool::new(false);

    unsafe extern "C-unwind" fn custom_extender(tif: *mut TiffHandle) {
        EXTENDER_CALLED.store(true, Ordering::SeqCst);
        let name = c_str_lit("ExtenderMergedTag");
        let info = make_field_info(65200, 1, 1, TiffDataType::Long, 1, 0, &name);
        // SAFETY: `tif` is the live handle passed into the active extender hook and `info` lives on stack.
        let rc = unsafe { TIFFMergeFieldInfo(tif, &info, 1) };
        EXTENDER_MERGE_RC.store(rc == 0, Ordering::SeqCst);
        // SAFETY: `tif` and `name` are valid for the duration of the extender hook.
        let found = unsafe { TIFFFindField(tif, 65200, 0) };
        assert!(!found.is_null());
        // SAFETY: `tif` and `name` are valid NUL-terminated inputs.
        let by_name = unsafe { TIFFFieldWithName(tif, name.as_ptr()) };
        assert!(!by_name.is_null());
    }

    EXTENDER_CALLED.store(false, Ordering::SeqCst);
    // SAFETY: Serialized by `extender_lock()` across tests.
    let prev = unsafe { TIFFSetTagExtender(Some(custom_extender)) };

    let h = HandleBox::open_write("w8");
    let tif = h.as_ptr();
    let tif_slot = Arc::new(AtomicUsize::new(tif as usize));
    {
        // SAFETY: `tif` is owned by live `HandleBox`.
        let h_ref = unsafe { &*tif };
        let mut pipe_ref = h_ref.pipe.borrow_mut();
        let doc = pipe_ref.as_mut().unwrap().doc_mut().unwrap();
        doc.set_doc_tag_extender(Some(make_c_doc_tag_extender(tif_slot)));
        doc.default_directory().unwrap();
    }
    assert!(EXTENDER_CALLED.load(Ordering::SeqCst));
    assert!(EXTENDER_MERGE_RC.load(Ordering::SeqCst));
    // SAFETY: Restores prior extender pointer under `extender_lock()`.
    unsafe { TIFFSetTagExtender(prev) };

    let n_c0_u16 = c_str_lit("ArrC0U16");
    let n_c16_ascii = c_str_lit("ArrC16Ascii");
    let n_c16_u8 = c_str_lit("ArrC16U8");
    let n_c16_i8 = c_str_lit("ArrC16I8");
    let n_c16_i16 = c_str_lit("ArrC16I16");
    let n_c16_u32 = c_str_lit("ArrC16U32");
    let n_c16_i32 = c_str_lit("ArrC16I32");
    let n_c16_u64 = c_str_lit("ArrC16U64");
    let n_c16_i64 = c_str_lit("ArrC16I64");
    let n_c16_f32 = c_str_lit("ArrC16F32");
    let n_c16_f64 = c_str_lit("ArrC16F64");
    let n_c32_u8 = c_str_lit("ArrC32U8");
    let n_c32_u32 = c_str_lit("ArrC32U32");
    let n_bad_empty = c_str_lit("");

    let infos = [
        make_field_info(65201, 3, 3, TiffDataType::Short, 1, 0, &n_c0_u16),
        make_field_info(65202, -1, -1, TiffDataType::Ascii, 1, 1, &n_c16_ascii),
        make_field_info(65203, -1, -1, TiffDataType::Byte, 1, 1, &n_c16_u8),
        make_field_info(65204, -1, -1, TiffDataType::Sbyte, 1, 1, &n_c16_i8),
        make_field_info(65205, -1, -1, TiffDataType::Sshort, 1, 1, &n_c16_i16),
        make_field_info(65206, -1, -1, TiffDataType::Long, 1, 1, &n_c16_u32),
        make_field_info(65207, -1, -1, TiffDataType::Slong, 1, 1, &n_c16_i32),
        make_field_info(65208, -1, -1, TiffDataType::Long8, 1, 1, &n_c16_u64),
        make_field_info(65209, -1, -1, TiffDataType::Slong8, 1, 1, &n_c16_i64),
        make_field_info(65210, -1, -1, TiffDataType::Float, 1, 1, &n_c16_f32),
        make_field_info(65211, -1, -1, TiffDataType::Double, 1, 1, &n_c16_f64),
        make_field_info(65212, -3, -3, TiffDataType::Undefined, 1, 1, &n_c32_u8),
        make_field_info(65213, -3, -3, TiffDataType::Long, 1, 1, &n_c32_u32),
    ];

    // SAFETY: `tif` is a live handle and `infos` contains valid `CTiffFieldInfo` descriptors.
    unsafe {
        assert_eq!(TIFFMergeFieldInfo(tif, infos.as_ptr(), infos.len() as u32), 0);

        let bad_info = CTiffFieldInfo {
            field_tag: 65299,
            field_readcount: 1,
            field_writecount: 1,
            field_type: 9999,
            field_bit: 65,
            field_oktochange: 1,
            field_passcount: 0,
            field_name: n_bad_empty.as_ptr().cast_mut(),
        };
        assert_eq!(TIFFMergeFieldInfo(tif, &bad_info, 1), -1);

        let c0_u16 = [10_u16, 20, 30];
        let s_c16 = b"hello\0";
        let v_u8 = [1_u8, 2, 3];
        let v_i8 = [-1_i8, 0, 127];
        let v_i16 = [-100_i16, 200];
        let v_u32 = [1000_u32, 2000];
        let v_i32 = [-1000_i32, 2000];
        let v_u64 = [10_000_000_000_u64, 20_000_000_000];
        let v_i64 = [-10_000_000_000_i64, 20_000_000_000];
        let v_f32 = [1.5_f32, -2.5];
        let v_f64 = [3.125_f64, -6.25];
        let v32_u8 = [9_u8, 8, 7, 6];
        let v32_u32 = [11_u32, 22, 33];

        assert_eq!(TIFFSetField(tif, 65200, 777_u32), 1);
        assert_eq!(TIFFSetField(tif, 65201, c0_u16.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65202, s_c16.len() as c_int, s_c16.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65203, 3_i32, v_u8.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65204, 3_i32, v_i8.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65205, 2_i32, v_i16.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65206, 2_i32, v_u32.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65207, 2_i32, v_i32.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65208, 2_i32, v_u64.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65209, 2_i32, v_i64.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65210, 2_i32, v_f32.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65211, 2_i32, v_f64.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65212, 4_u32, v32_u8.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65213, 3_u32, v32_u32.as_ptr()), 1);

        let mut g_u16p: *const u16 = null();
        let (mut c16, mut p_ascii) = (0_u16, null::<c_char>());
        let mut p_u8: *const u8 = null();
        let mut p_i8: *const i8 = null();
        let mut p_i16: *const i16 = null();
        let mut p_u32: *const u32 = null();
        let mut p_i32: *const i32 = null();
        let mut p_u64: *const u64 = null();
        let mut p_i64: *const i64 = null();
        let mut p_f32: *const f32 = null();
        let mut p_f64: *const f64 = null();
        let (mut c32, mut p32_u8, mut p32_u32) = (0_u32, null::<u8>(), null::<u32>());

        assert_eq!(TIFFGetField(tif, 65201, &mut g_u16p), 1);
        assert_eq!(std::slice::from_raw_parts(g_u16p, 3), &c0_u16);
        assert_eq!(TIFFGetField(tif, 65202, &mut c16, &mut p_ascii), 1);
        assert_eq!(c16, 6);
        assert_eq!(CStr::from_ptr(p_ascii).to_str().unwrap(), "hello");
        assert_eq!(TIFFGetField(tif, 65203, &mut c16, &mut p_u8), 1);
        assert_eq!(std::slice::from_raw_parts(p_u8, 3), &v_u8);
        assert_eq!(TIFFGetField(tif, 65204, &mut c16, &mut p_i8), 1);
        assert_eq!(std::slice::from_raw_parts(p_i8, 3), &v_i8);
        assert_eq!(TIFFGetField(tif, 65205, &mut c16, &mut p_i16), 1);
        assert_eq!(std::slice::from_raw_parts(p_i16, 2), &v_i16);
        assert_eq!(TIFFGetField(tif, 65206, &mut c16, &mut p_u32), 1);
        assert_eq!(std::slice::from_raw_parts(p_u32, 2), &v_u32);
        assert_eq!(TIFFGetField(tif, 65207, &mut c16, &mut p_i32), 1);
        assert_eq!(std::slice::from_raw_parts(p_i32, 2), &v_i32);
        assert_eq!(TIFFGetField(tif, 65208, &mut c16, &mut p_u64), 1);
        assert_eq!(std::slice::from_raw_parts(p_u64, 2), &v_u64);
        assert_eq!(TIFFGetField(tif, 65209, &mut c16, &mut p_i64), 1);
        assert_eq!(std::slice::from_raw_parts(p_i64, 2), &v_i64);
        assert_eq!(TIFFGetField(tif, 65210, &mut c16, &mut p_f32), 1);
        assert_eq!(std::slice::from_raw_parts(p_f32, 2), &v_f32);
        assert_eq!(TIFFGetField(tif, 65211, &mut c16, &mut p_f64), 1);
        assert_eq!(std::slice::from_raw_parts(p_f64, 2), &v_f64);
        assert_eq!(TIFFGetField(tif, 65212, &mut c32, &mut p32_u8), 1);
        assert_eq!(c32, 4);
        assert_eq!(std::slice::from_raw_parts(p32_u8, 4), &v32_u8);
        assert_eq!(TIFFGetField(tif, 65213, &mut c32, &mut p32_u32), 1);
        assert_eq!(c32, 3);
        assert_eq!(std::slice::from_raw_parts(p32_u32, 3), &v32_u32);

        assert_eq!(TIFFSetField(tif, 65203, 2_i32, null::<u8>()), 0);

        let cnt = TIFFGetTagListCount(tif);
        assert!(cnt > 0);
        let mut saw_custom = false;
        for i in 0..cnt {
            if TIFFGetTagListEntry(tif, i) == 65201 {
                saw_custom = true;
            }
        }
        assert!(saw_custom);
        assert_eq!(TIFFGetTagListEntry(tif, cnt + 100), u32::MAX);
        assert_eq!(TIFFUnsetField(tif, 65201), 1);
        assert_eq!(TIFFGetField(tif, 65201, &mut g_u16p), 0);
        assert_eq!(TIFFUnsetField(tif, 65201), 1);
        assert_eq!(TIFFUnsetField(tif, TIFFTAG_PERSAMPLE), 1);

        let f_w = TIFFFindField(tif, TIFFTAG_IMAGEWIDTH, 0);
        let f_w_long = TIFFFindField(tif, TIFFTAG_IMAGEWIDTH, 4);
        let f_w_wrong = TIFFFindField(tif, TIFFTAG_IMAGEWIDTH, 3);
        let f_missing = TIFFFindField(tif, 65999, 0);
        assert!(!f_w.is_null());
        assert!(!f_w_long.is_null());
        assert!(f_w_wrong.is_null());
        assert!(f_missing.is_null());

        assert_eq!(TIFFFieldTag(f_w), TIFFTAG_IMAGEWIDTH);
        assert_eq!(CStr::from_ptr(TIFFFieldName(f_w)).to_str().unwrap(), "ImageWidth");
        assert_eq!(TIFFFieldDataType(f_w), 4);
        assert_eq!(TIFFFieldPassCount(f_w), 0);
        assert_eq!(TIFFFieldReadCount(f_w), 1);
        assert_eq!(TIFFFieldWriteCount(f_w), 1);
        assert_eq!(TIFFFieldSetGetSize(f_w), 4);
        assert_eq!(TIFFFieldSetGetCountSize(f_w), 0);
        assert_eq!(TIFFFieldIsAnonymous(f_w), 0);

        let f_c16 = TIFFFieldWithTag(tif, 65203);
        let f_c32 = TIFFFieldWithName(tif, n_c32_u32.as_ptr());
        let f_tf = TIFFFindField(tif, TIFFTAG_TRANSFERFUNCTION, 0);
        assert!(!f_c16.is_null());
        assert!(!f_c32.is_null());
        assert!(!f_tf.is_null());
        assert_eq!(TIFFFieldPassCount(f_c16), 1);
        assert_eq!(TIFFFieldSetGetSize(f_c16), 1);
        assert_eq!(TIFFFieldSetGetCountSize(f_c16), 2);
        assert_eq!(TIFFFieldSetGetSize(f_c32), 4);
        assert_eq!(TIFFFieldSetGetCountSize(f_c32), 4);
        assert_eq!(TIFFFieldSetGetSize(f_tf), 1);

        assert!(TIFFFieldWithTag(tif, 65999).is_null());
        assert!(TIFFFieldWithName(tif, c_str_lit("NoSuchTagXYZ").as_ptr()).is_null());

        for dt in 1..=18_i32 {
            if matches!(dt, 14 | 15) {
                continue;
            }
            assert!(TIFFDataWidth(dt) > 0, "TIFFDataWidth({dt}) should be > 0");
        }

        let exif = _TIFFGetExifFields();
        let gps = _TIFFGetGpsFields();
        assert!(!exif.is_null());
        assert!(!gps.is_null());
        assert_eq!((*exif).array_type, 1);
        assert_eq!((*gps).array_type, 2);
        assert!((*exif).count > 10);
        assert!((*gps).count > 10);
        assert!(!(*exif).fields.is_null());
        assert!(!(*gps).fields.is_null());
    }
}

#[test]
fn test_tag_methods_chaining_and_printdir() {
    let _dg = diag_handler_lock();
    static HOOK_CALLED: AtomicUsize = AtomicUsize::new(0);
    static PRINT_HOOK_CALLED: AtomicBool = AtomicBool::new(false);
    static SAVED_VSET: OnceLock<VGetSetFn> = OnceLock::new();
    static SAVED_VGET: OnceLock<VGetSetFn> = OnceLock::new();
    static SAVED_PRINT: OnceLock<PrintDirFn> = OnceLock::new();

    unsafe extern "C-unwind" fn custom_vset(tif: *mut TiffHandle, tag: u32, ap: *mut c_void) -> c_int {
        HOOK_CALLED.fetch_add(1, Ordering::SeqCst);
        let orig = SAVED_VSET.get().copied().flatten().unwrap();
        // SAFETY: Forwards intact `TIFFVSetField` arguments to original hook.
        unsafe { orig(tif, tag, ap) }
    }

    unsafe extern "C-unwind" fn custom_vget(tif: *mut TiffHandle, tag: u32, ap: *mut c_void) -> c_int {
        HOOK_CALLED.fetch_add(1, Ordering::SeqCst);
        let orig = SAVED_VGET.get().copied().flatten().unwrap();
        // SAFETY: Forwards intact `TIFFVGetField` arguments to original hook.
        unsafe { orig(tif, tag, ap) }
    }

    unsafe extern "C-unwind" fn custom_print(tif: *mut TiffHandle, fd: *mut c_void, flags: c_long) {
        PRINT_HOOK_CALLED.store(true, Ordering::SeqCst);
        if let Some(orig) = SAVED_PRINT.get().copied().flatten() {
            // SAFETY: Forwards intact `TIFFPrintDirectory` arguments to optional original hook.
            unsafe { orig(tif, fd, flags) };
        }
    }

    let _ = SAVED_VSET.set(Some(libtiff_rs_default_vsetfield));
    let _ = SAVED_VGET.set(Some(libtiff_rs_default_vgetfield));

    let bytes = build_written_tiff(false, false, 2);
    let h = HandleBox::open_mem(bytes, "r");
    let tif = h.as_ptr();

    // SAFETY: `tif` is valid and `tmpfile()` yields a valid C `FILE *` closed before return.
    unsafe {
        let tm: *mut CTiffTagMethods = TIFFAccessTagMethods(tif);
        assert!(!tm.is_null());
        assert!((*tm).printdir.is_none());
        let _ = SAVED_PRINT.set((*tm).printdir);

        (*tm).vsetfield = Some(custom_vset);
        (*tm).vgetfield = Some(custom_vget);
        (*tm).printdir = Some(custom_print);

        HOOK_CALLED.store(0, Ordering::SeqCst);
        PRINT_HOOK_CALLED.store(false, Ordering::SeqCst);

        assert_eq!(TIFFSetField(tif, TIFFTAG_IMAGEDESCRIPTION, c_str_lit("Hooked").as_ptr()), 1);
        let mut w = 0_u32;
        assert_eq!(TIFFGetField(tif, TIFFTAG_IMAGEWIDTH, &mut w), 1);
        assert_eq!(w, 16);

        let mut fill = 0_u16;
        assert_eq!(TIFFGetFieldDefaulted(tif, TIFFTAG_FILLORDER, &mut fill), 1);
        assert_eq!(fill, 1);
        assert_eq!(HOOK_CALLED.load(Ordering::SeqCst), 2);

        let fp = tmpfile();
        assert!(!fp.is_null());
        TIFFPrintDirectory(tif, fp, 0x7);
        assert!(PRINT_HOOK_CALLED.load(Ordering::SeqCst));
        rewind(fp);
        let mut buf = vec![0_u8; 4096];
        let n = fread(buf.as_mut_ptr().cast::<c_void>(), 1, buf.len(), fp);
        fclose(fp);
        let text = String::from_utf8_lossy(&buf[..n]);
        assert!(text.contains("Image Width:"), "printdir output: {text}");
        assert!(text.contains("Hooked"), "printdir output: {text}");

        (*tm).vsetfield = None;
        (*tm).vgetfield = None;
        (*tm).printdir = None;
        assert_eq!(TIFFSetField(tif, TIFFTAG_IMAGEWIDTH, 10_u32), 0);
        assert_eq!(TIFFGetField(tif, TIFFTAG_IMAGEWIDTH, &mut w), 0);
        TIFFPrintDirectory(tif, null_mut(), 0);
        libtiff_rs_default_printdir(tif, null_mut(), 0);
    }
}

#[test]
fn test_lazy_striles_anonymous_tags_and_rewrite_field() {
    let _dg = diag_handler_lock();
    let striped_bytes = build_written_tiff(false, true, 3);
    for mode in ["rD", "rO"] {
        let h = HandleBox::open_mem(striped_bytes.clone(), mode);
        let tif = h.as_ptr();
        // SAFETY: `tif` is a valid live handle opened over `striped_bytes`.
        unsafe {
            let mut offs: *const u64 = null();
            let mut bcs: *const u64 = null();
            assert_eq!(TIFFGetField(tif, TIFFTAG_STRIPOFFSETS, &mut offs), 1);
            assert_eq!(TIFFGetField(tif, TIFFTAG_STRIPBYTECOUNTS, &mut bcs), 1);
            assert!(!offs.is_null());
            assert!(!bcs.is_null());
            let offs_s = std::slice::from_raw_parts(offs, 3);
            let bcs_s = std::slice::from_raw_parts(bcs, 3);
            assert!(offs_s[0] < offs_s[1] && offs_s[1] < offs_s[2]);
            assert_eq!(bcs_s, &[128_u64, 128, 128]);
            let mut toffs: *const u64 = null();
            assert_eq!(TIFFGetField(tif, TIFFTAG_TILEOFFSETS, &mut toffs), 0);
            assert_eq!(TIFFGetFieldDefaulted(tif, TIFFTAG_STRIPOFFSETS, &mut offs), 1);
            assert_eq!(TIFFSetField(tif, TIFFTAG_STRIPOFFSETS, offs), 0);

            let f_anon_l = TIFFFindField(tif, 65010, 0);
            let f_anon_a = TIFFFindField(tif, 65011, 0);
            assert!(!f_anon_l.is_null());
            assert!(!f_anon_a.is_null());
            assert_eq!(TIFFFieldIsAnonymous(f_anon_l), 1);
            assert_eq!(TIFFFieldIsAnonymous(f_anon_a), 1);
            let mut c32 = 0_u32;
            let mut lptr: *const u32 = null();
            assert_eq!(TIFFGetField(tif, 65010, &mut c32, &mut lptr), 1);
            assert_eq!(c32, 2);
            assert_eq!(std::slice::from_raw_parts(lptr, 2), &[111_u32, 222]);
        }
    }

    let tiled_bytes = build_written_tiff(true, false, 1);
    for mode in ["rD", "rO"] {
        let h = HandleBox::open_mem(tiled_bytes.clone(), mode);
        let tif = h.as_ptr();
        // SAFETY: `tif` is a valid live handle opened over `tiled_bytes`.
        unsafe {
            let mut toffs: *const u64 = null();
            let mut tbcs: *const u64 = null();
            assert_eq!(TIFFGetField(tif, TIFFTAG_TILEOFFSETS, &mut toffs), 1);
            assert_eq!(TIFFGetField(tif, TIFFTAG_TILEBYTECOUNTS, &mut tbcs), 1);
            assert!(*toffs > 0);
            assert_eq!(*tbcs, 256);
            let mut soffs: *const u64 = null();
            assert_eq!(TIFFGetField(tif, TIFFTAG_STRIPOFFSETS, &mut soffs), 0);
        }
    }

    let backing = SharedMemIo::new("rw.tif");
    {
        let mut pipe = TiffPipeline::open(Box::new(backing.clone()), "w").unwrap();
        let sw = c_str_lit("initial_sw_string_padded");
        {
            let doc = pipe.doc_mut().unwrap();
            doc.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
            doc.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
            doc.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
            doc.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
            doc.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_NONE]))
                .unwrap();
            doc.set_field(
                TIFFTAG_PHOTOMETRIC,
                TagValue::Short(vec![PHOTOMETRIC_MINISBLACK]),
            )
            .unwrap();
            doc.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_CONTIG]))
                .unwrap();
            doc.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![8])).unwrap();
            doc.set_field(TIFFTAG_ORIENTATION, TagValue::Short(vec![1])).unwrap();
            doc.set_field(TIFFTAG_SOFTWARE, TagValue::Ascii(sw.as_bytes_with_nul().to_vec()))
                .unwrap();
        }
        pipe.write_encoded_strip(0, &[9_u8; 64]).unwrap();
        pipe.write_directory().unwrap();
    }

    let rw_io = Box::new(backing.clone());
    let pipe = TiffPipeline::open(rw_io, "r+").unwrap();
    let h_rw = HandleBox::from_pipeline(Some(pipe), "rw.tif", 2);
    let tif_rw = h_rw.as_ptr();
    // SAFETY: `tif_rw` is writable (`"r+"`) with valid mutable slice buffers for `_TIFFRewriteField`.
    unsafe {
        let mut new_sw = b"updated_sw\0".to_vec();
        assert_eq!(
            _TIFFRewriteField(
                tif_rw,
                TIFFTAG_SOFTWARE as u16,
                TiffDataType::Ascii.as_u16() as c_int,
                new_sw.len() as isize,
                new_sw.as_mut_ptr().cast::<c_void>(),
            ),
            1
        );
        let mut new_orient = [4_u16];
        assert_eq!(
            _TIFFRewriteField(
                tif_rw,
                TIFFTAG_ORIENTATION as u16,
                TiffDataType::Short.as_u16() as c_int,
                1,
                new_orient.as_mut_ptr().cast::<c_void>(),
            ),
            1
        );
        assert_eq!(
            _TIFFRewriteField(
                tif_rw,
                65432,
                TiffDataType::Long.as_u16() as c_int,
                1,
                new_orient.as_mut_ptr().cast::<c_void>(),
            ),
            0
        );
    }
    drop(h_rw);
    let reopened = HandleBox::open_mem(backing.bytes(), "r");
    // SAFETY: `reopened` is live and reads back rewritten ASCII and SHORT tags.
    unsafe {
        let mut got_sw: *const c_char = null();
        let mut got_or = 0_u16;
        assert_eq!(TIFFGetField(reopened.as_ptr(), TIFFTAG_SOFTWARE, &mut got_sw), 1);
        assert_eq!(TIFFGetField(reopened.as_ptr(), TIFFTAG_ORIENTATION, &mut got_or), 1);
        assert_eq!(CStr::from_ptr(got_sw).to_str().unwrap(), "updated_sw");
        assert_eq!(got_or, 4);
    }

    let mut b = [1_u8, 2];
    let mut sb = [-1_i8, -2];
    let mut u = [3_u8, 4];
    let mut ss = [-10_i16];
    let mut l = [100_u32];
    let mut sl = [-100_i32];
    let mut ifd = [200_u32];
    let mut l8 = [300_u64];
    let mut sl8 = [-300_i64];
    let mut ifd8 = [400_u64];
    let mut rat = [1_u32, 2];
    let mut srat = [-1_i32, 2];
    let mut f = [1.25_f32];
    let mut d = [2.5_f64];
    assert!(raw_ptr_to_tag_value(TiffDataType::Byte, 2, b.as_mut_ptr().cast()).is_some());
    assert!(raw_ptr_to_tag_value(TiffDataType::Sbyte, 2, sb.as_mut_ptr().cast()).is_some());
    assert!(raw_ptr_to_tag_value(TiffDataType::Undefined, 2, u.as_mut_ptr().cast()).is_some());
    assert!(raw_ptr_to_tag_value(TiffDataType::Sshort, 1, ss.as_mut_ptr().cast()).is_some());
    assert!(raw_ptr_to_tag_value(TiffDataType::Long, 1, l.as_mut_ptr().cast()).is_some());
    assert!(raw_ptr_to_tag_value(TiffDataType::Slong, 1, sl.as_mut_ptr().cast()).is_some());
    assert!(raw_ptr_to_tag_value(TiffDataType::Ifd, 1, ifd.as_mut_ptr().cast()).is_some());
    assert!(raw_ptr_to_tag_value(TiffDataType::Long8, 1, l8.as_mut_ptr().cast()).is_some());
    assert!(raw_ptr_to_tag_value(TiffDataType::Slong8, 1, sl8.as_mut_ptr().cast()).is_some());
    assert!(raw_ptr_to_tag_value(TiffDataType::Ifd8, 1, ifd8.as_mut_ptr().cast()).is_some());
    assert!(raw_ptr_to_tag_value(TiffDataType::Rational, 1, rat.as_mut_ptr().cast()).is_some());
    assert!(raw_ptr_to_tag_value(TiffDataType::Srational, 1, srat.as_mut_ptr().cast()).is_some());
    assert!(raw_ptr_to_tag_value(TiffDataType::Float, 1, f.as_mut_ptr().cast()).is_some());
    assert!(raw_ptr_to_tag_value(TiffDataType::Double, 1, d.as_mut_ptr().cast()).is_some());
    assert!(raw_ptr_to_tag_value(TiffDataType::Notype, 0, null()).is_none());
}

#[test]
fn test_codec_pseudo_tags() {
    let _dg = diag_handler_lock();
    let hj = HandleBox::open_write("w");
    let tj = hj.as_ptr();
    // SAFETY: `tj` is a valid live writable handle with stack out-pointers.
    unsafe {
        assert_eq!(TIFFSetField(tj, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_JPEG)), 1);
        assert_eq!(TIFFSetField(tj, TIFFTAG_JPEGQUALITY, 85_i32), 1);
        assert_eq!(TIFFSetField(tj, TIFFTAG_JPEGCOLORMODE, 1_i32), 1);
        assert_eq!(TIFFSetField(tj, TIFFTAG_JPEGTABLESMODE, 3_i32), 1);
        let jtables = [0xFF_u8, 0xD8, 0xFF, 0xD9];
        assert_eq!(TIFFSetField(tj, TIFFTAG_JPEGTABLES, 4_u32, jtables.as_ptr()), 1);

        let (mut q, mut cm, mut tm) = (0_i32, 0_i32, 0_i32);
        let (mut jt_len, mut jt_ptr) = (0_u32, null::<u8>());
        assert_eq!(TIFFGetField(tj, TIFFTAG_JPEGQUALITY, &mut q), 1);
        assert_eq!(TIFFGetField(tj, TIFFTAG_JPEGCOLORMODE, &mut cm), 1);
        assert_eq!(TIFFGetField(tj, TIFFTAG_JPEGTABLESMODE, &mut tm), 1);
        assert_eq!(TIFFGetField(tj, TIFFTAG_JPEGTABLES, &mut jt_len, &mut jt_ptr), 1);
        assert_eq!((q, cm, tm, jt_len), (85, 1, 3, 4));
        assert_eq!(std::slice::from_raw_parts(jt_ptr, 4), &jtables);
    }

    for &(comp, tag, val) in &[
        (COMPRESSION_ADOBE_DEFLATE, TIFFTAG_ZIPQUALITY, 6_i32),
        (COMPRESSION_ZSTD, TIFFTAG_ZSTD_LEVEL, 5_i32),
        (COMPRESSION_LZMA, TIFFTAG_LZMAPRESET, 4_i32),
        (COMPRESSION_WEBP, TIFFTAG_WEBP_LEVEL, 80_i32),
        (COMPRESSION_WEBP, TIFFTAG_WEBP_LOSSLESS, 1_i32),
        (COMPRESSION_WEBP, TIFFTAG_WEBP_LOSSLESS_EXACT, 1_i32),
    ] {
        let h = HandleBox::open_write("w");
        let tif = h.as_ptr();
        // SAFETY: `tif` is a valid live handle testing deflate/zstd/lzma/webp pseudo-tags.
        unsafe {
            assert_eq!(TIFFSetField(tif, TIFFTAG_COMPRESSION, c_int::from(comp)), 1);
            if comp == COMPRESSION_ADOBE_DEFLATE {
                assert_eq!(TIFFSetField(tif, TIFFTAG_PREDICTOR, 2_i32), 1);
                let mut pred = 0_u16;
                assert_eq!(TIFFGetField(tif, TIFFTAG_PREDICTOR, &mut pred), 1);
                assert_eq!(pred, 2);
            }
            assert_eq!(TIFFSetField(tif, tag, val), 1);
            let mut got = 0_i32;
            assert_eq!(TIFFGetField(tif, tag, &mut got), 1);
            assert_eq!(got, val);
        }
    }

    let hl = HandleBox::open_write("w");
    let tl = hl.as_ptr();
    // SAFETY: `tl` is a valid live handle testing LERC pseudo-tags.
    unsafe {
        assert_eq!(TIFFSetField(tl, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_LERC)), 1);
        assert_eq!(TIFFSetField(tl, TIFFTAG_LERC_VERSION, 4_u32), 1);
        assert_eq!(TIFFSetField(tl, TIFFTAG_LERC_ADD_COMPRESSION, 1_u32), 1);
        assert_eq!(TIFFSetField(tl, TIFFTAG_LERC_MAXZERROR, 0.05_f64), 1);
        let lerc_params = [4_u32, 2_u32];
        assert_eq!(
            TIFFSetField(tl, TIFFTAG_LERC_PARAMETERS, 2_u32, lerc_params.as_ptr()),
            1
        );

        let (mut lv, mut la) = (0_u32, 0_u32);
        let mut lerr = 0.0_f64;
        let (mut lp_cnt, mut lp_ptr) = (0_u32, null::<u32>());
        assert_eq!(TIFFGetField(tl, TIFFTAG_LERC_VERSION, &mut lv), 1);
        assert_eq!(TIFFGetField(tl, TIFFTAG_LERC_ADD_COMPRESSION, &mut la), 1);
        assert_eq!(TIFFGetField(tl, TIFFTAG_LERC_MAXZERROR, &mut lerr), 1);
        assert_eq!(
            TIFFGetField(tl, TIFFTAG_LERC_PARAMETERS, &mut lp_cnt, &mut lp_ptr),
            1
        );
        assert_eq!(lv, 4);
        assert_eq!(la, 2);
        assert!((lerr - 0.05).abs() < 1e-9);
        assert_eq!(lp_cnt, 2);
        assert_eq!(std::slice::from_raw_parts(lp_ptr, 2), &lerc_params);
    }

    let hf3 = HandleBox::open_write("w");
    let tf3 = hf3.as_ptr();
    // SAFETY: `tf3` is a valid live handle testing Fax3 pseudo-tags.
    unsafe {
        assert_eq!(
            TIFFSetField(tf3, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_CCITTFAX3)),
            1
        );
        assert_eq!(TIFFSetField(tf3, TIFFTAG_FAXMODE, 0_i32), 1);
        assert_eq!(TIFFSetField(tf3, TIFFTAG_GROUP3OPTIONS, 5_u32), 1);
        assert_eq!(TIFFSetField(tf3, TIFFTAG_CLEANFAXDATA, 1_i32), 1);
        assert_eq!(TIFFSetField(tf3, TIFFTAG_CONSECUTIVEBADFAXLINES, 3_u32), 1);
        assert_eq!(TIFFSetField(tf3, TIFFTAG_BADFAXLINES, 12_u32), 1);

        let mut fm = -1_i32;
        let (mut g3, mut bad, mut cbad) = (0_u32, 0_u32, 0_u32);
        let mut clean = 0_u16;
        assert_eq!(TIFFGetField(tf3, TIFFTAG_FAXMODE, &mut fm), 1);
        assert_eq!(TIFFGetField(tf3, TIFFTAG_GROUP3OPTIONS, &mut g3), 1);
        assert_eq!(TIFFGetField(tf3, TIFFTAG_CLEANFAXDATA, &mut clean), 1);
        assert_eq!(TIFFGetField(tf3, TIFFTAG_CONSECUTIVEBADFAXLINES, &mut cbad), 1);
        assert_eq!(TIFFGetField(tf3, TIFFTAG_BADFAXLINES, &mut bad), 1);
        assert_eq!((fm, g3, clean, cbad, bad), (0, 5, 1, 3, 12));
    }
    let hf4 = HandleBox::open_write("w");
    let tf4 = hf4.as_ptr();
    // SAFETY: `tf4` is a valid live handle testing Fax4 options.
    unsafe {
        assert_eq!(
            TIFFSetField(tf4, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_CCITTFAX4)),
            1
        );
        assert_eq!(TIFFSetField(tf4, TIFFTAG_GROUP4OPTIONS, 0_u32), 1);
        let mut g4 = 99_u32;
        assert_eq!(TIFFGetField(tf4, TIFFTAG_GROUP4OPTIONS, &mut g4), 1);
        assert_eq!(g4, 0);
    }

    let hp = HandleBox::open_write("w");
    let tp = hp.as_ptr();
    // SAFETY: `tp` is a valid live handle testing PixarLog pseudo-tags.
    unsafe {
        assert_eq!(
            TIFFSetField(tp, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_PIXARLOG)),
            1
        );
        assert_eq!(TIFFSetField(tp, TIFFTAG_PIXARLOGDATAFMT, 1_i32), 1);
        assert_eq!(TIFFSetField(tp, TIFFTAG_PIXARLOGQUALITY, 6_i32), 1);
        let (mut fmt, mut qual) = (0_i32, 0_i32);
        assert_eq!(TIFFGetField(tp, TIFFTAG_PIXARLOGDATAFMT, &mut fmt), 1);
        assert_eq!(TIFFGetField(tp, TIFFTAG_PIXARLOGQUALITY, &mut qual), 1);
        assert_eq!((fmt, qual), (1, 6));
    }

    let hs = HandleBox::open_write("w");
    let ts = hs.as_ptr();
    // SAFETY: `ts` is a valid live handle testing SGILog pseudo-tags.
    unsafe {
        assert_eq!(
            TIFFSetField(ts, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_SGILOG)),
            1
        );
        assert_eq!(TIFFSetField(ts, TIFFTAG_SGILOGDATAFMT, 2_i32), 1);
        assert_eq!(TIFFSetField(ts, TIFFTAG_SGILOGENCODE, 1_i32), 1);
        let (mut sfmt, mut senc) = (0_i32, 99_i32);
        assert_eq!(TIFFGetField(ts, TIFFTAG_SGILOGDATAFMT, &mut sfmt), 1);
        assert_eq!(TIFFGetField(ts, TIFFTAG_SGILOGENCODE, &mut senc), 0);
        assert_eq!((sfmt, senc), (2, 99));
    }
}

#[test]
fn test_additional_edge_cases_and_gps_fields() {
    let _dg = diag_handler_lock();
    // 1. Extender failure inside active extender callback.
    {
        unsafe extern "C-unwind" fn failing_extender(tif: *mut TiffHandle) {
            let empty_name = c_str_lit("");
            let bad_fi = CTiffFieldInfo {
                field_tag: 65350,
                field_readcount: 1,
                field_writecount: 1,
                field_type: 9999,
                field_bit: 65,
                field_oktochange: 1,
                field_passcount: 0,
                field_name: empty_name.as_ptr().cast_mut(),
            };
            // SAFETY: Valid handle & descriptor inside active extender hook.
            assert_eq!(unsafe { TIFFMergeFieldInfo(tif, &bad_fi, 1) }, -1);
        }
        // SAFETY: Serialized by `extender_lock()`.
        let prev = unsafe { TIFFSetTagExtender(Some(failing_extender)) };
        let h = HandleBox::open_write("w");
        let tif = h.as_ptr();
        let slot = Arc::new(AtomicUsize::new(tif as usize));
        {
            // SAFETY: `tif` owns live `TiffHandle`.
            let hr = unsafe { &*tif };
            let mut p = hr.pipe.borrow_mut();
            let d = p.as_mut().unwrap().doc_mut().unwrap();
            d.set_doc_tag_extender(Some(make_c_doc_tag_extender(slot)));
            d.default_directory().unwrap();
        }
        // SAFETY: Restores prior extender.
        unsafe { TIFFSetTagExtender(prev) };
    }

    let h = HandleBox::open_write("w");
    let tif = h.as_ptr();
    let n_rat_arr = c_str_lit("CustomRatArr");
    let n_srat_arr = c_str_lit("CustomSRatArr");
    let n_drat_arr = c_str_lit("CustomDRatArr");
    let n_dsrat_arr = c_str_lit("CustomDSRatArr");
    let n_f32_arr = c_str_lit("CustomC32F32");
    let n_f64_arr = c_str_lit("CustomC32F64");
    let n_i8_arr = c_str_lit("CustomC32I8");
    let n_i16_arr = c_str_lit("CustomC32I16");
    let n_i32_arr = c_str_lit("CustomC32I32");
    let n_u64_arr = c_str_lit("CustomC32U64");
    let n_i64_arr = c_str_lit("CustomC32I64");
    let n_ifd_arr = c_str_lit("CustomC32Ifd");
    let n_ifd8_arr = c_str_lit("CustomC32Ifd8");
    let n_asc_c32 = c_str_lit("CustomC32Asc");
    let n_other = c_str_lit("CustomOther");

    let infos = [
        make_field_info(65300, -1, -1, TiffDataType::Rational, 1, 1, &n_rat_arr),
        make_field_info(65301, -1, -1, TiffDataType::Srational, 1, 1, &n_srat_arr),
        make_field_info(65302, 2, 2, TiffDataType::Rational, 1, 0, &n_drat_arr),
        make_field_info(65303, 2, 2, TiffDataType::Srational, 1, 0, &n_dsrat_arr),
        make_field_info(65304, -3, -3, TiffDataType::Float, 1, 1, &n_f32_arr),
        make_field_info(65305, -3, -3, TiffDataType::Double, 1, 1, &n_f64_arr),
        make_field_info(65306, -3, -3, TiffDataType::Sbyte, 1, 1, &n_i8_arr),
        make_field_info(65307, -3, -3, TiffDataType::Sshort, 1, 1, &n_i16_arr),
        make_field_info(65308, -3, -3, TiffDataType::Slong, 1, 1, &n_i32_arr),
        make_field_info(65309, -3, -3, TiffDataType::Long8, 1, 1, &n_u64_arr),
        make_field_info(65310, -3, -3, TiffDataType::Slong8, 1, 1, &n_i64_arr),
        make_field_info(65311, -3, -3, TiffDataType::Ifd, 1, 1, &n_ifd_arr),
        make_field_info(65312, -3, -3, TiffDataType::Ifd8, 1, 1, &n_ifd8_arr),
        make_field_info(65313, -3, -3, TiffDataType::Ascii, 1, 1, &n_asc_c32),
        make_field_info(65314, 1, 1, TiffDataType::Notype, 1, 0, &n_other),
    ];

    // SAFETY: `tif` is a live writable handle with valid descriptors and stack buffers.
    unsafe {
        assert_eq!(TIFFMergeFieldInfo(tif, infos.as_ptr(), infos.len() as u32), 0);
        // SetGetSize/CountSize for Other/Notype returns 1 / 0 matching upstream `TIFFFieldSetGetSize`.
        let f_other = TIFFFindField(tif, 65314, 0);
        assert_eq!(TIFFFieldSetGetSize(f_other), 1);
        assert_eq!(TIFFFieldSetGetCountSize(f_other), 0);
        assert_eq!(TIFFSetField(tif, 65314, 1_i32), 0);

        // GPS IFD fields test `Spp`/rational/double edge cases.
        let gps_arr = _TIFFGetGpsFields();
        assert!(!gps_arr.is_null());
        let first_gps_tag = (*(*gps_arr).fields).field_tag;
        assert!(first_gps_tag < 65000);

        // Rational/SRational edge values (`0.0`, `<0.0`, `> u32::MAX`, `NaN`) + deferred JPEGQUALITY.
        assert_eq!(TIFFSetField(tif, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_JPEG)), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_JPEGQUALITY, 200_i32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_NONE)), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_XRESOLUTION, -1.0_f64), 0);
        assert_eq!(TIFFSetField(tif, TIFFTAG_XPOSITION, 0.0_f64), 1);
        let rat_ok = [0.25_f32, 1.5_f32];
        let srat_ok = [-0.5_f32, 3.25_f32];
        let rat_bad = [-1.0_f32, f32::NAN];
        let drat_bad = [1e15_f64, 2.0_f64];
        let dsrat_bad = [1e15_f64, -2.0_f64];
        assert_eq!(TIFFSetField(tif, 65300, 2_i32, rat_ok.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65301, 2_i32, srat_ok.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65300, 2_i32, rat_bad.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65302, drat_bad.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65303, dsrat_bad.as_ptr()), 1);

        // Empty C16 / C32 arrays (count == 0).
        let empty_u8 = [0_u8; 0];
        let empty_f32 = [0_f32; 0];
        let empty_f64 = [0_f64; 0];
        assert_eq!(TIFFSetField(tif, 65313, 0_u32, "".as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65304, 0_u32, empty_f32.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65305, 0_u32, empty_f64.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65306, 0_u32, empty_u8.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65307, 0_u32, empty_u8.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65308, 0_u32, empty_u8.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65309, 0_u32, empty_u8.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65310, 0_u32, empty_u8.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65311, 0_u32, empty_u8.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65312, 0_u32, empty_u8.as_ptr()), 1);
        let (mut c32, mut pvoid): (u32, *const c_void) = (99, null());
        assert_eq!(TIFFGetField(tif, 65304, &mut c32, &mut pvoid), 1);
        assert_eq!(c32, 0);
        assert!(pvoid.is_null());
        assert_eq!(TIFFGetField(tif, 65313, &mut c32, &mut pvoid), 1);
        assert_eq!(c32, 1);

        // Non-zero C32 Ifd & Float & Double & U64 coercion (`TIFF_IFD` uses `TIFF_SETGET_C32_IFD8` -> `u64` array).
        let ifd_vals = [1024_u64, 2048];
        let f_vals = [1.5_f32, 2.5];
        let d_vals = [10.25_f64, 20.5];
        assert_eq!(TIFFSetField(tif, 65311, 2_u32, ifd_vals.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65304, 2_u32, f_vals.as_ptr()), 1);
        assert_eq!(TIFFSetField(tif, 65305, 2_u32, d_vals.as_ptr()), 1);
        let (mut p_ifd, mut p_f, mut p_d) = (null::<u64>(), null::<f32>(), null::<f64>());
        assert_eq!(TIFFGetField(tif, 65311, &mut c32, &mut p_ifd), 1);
        assert_eq!(TIFFGetField(tif, 65304, &mut c32, &mut p_f), 1);
        assert_eq!(TIFFGetField(tif, 65305, &mut c32, &mut p_d), 1);
        assert_eq!(std::slice::from_raw_parts(p_ifd, 2), &ifd_vals);

        // SMinSampleValue / SMaxSampleValue canceled on SamplesPerPixel change, then scalar->persample array expansion.
        assert_eq!(TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, 8_i32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, 1_i32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_SMINSAMPLEVALUE, 5.0_f64), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_SMAXSAMPLEVALUE, 200.0_f64), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, 3_i32), 1);
        let (mut pmin, mut pmax) = (null::<f64>(), null::<f64>());
        assert_eq!(TIFFGetField(tif, TIFFTAG_SMINSAMPLEVALUE, &mut pmin), 0);
        assert_eq!(TIFFGetField(tif, TIFFTAG_SMAXSAMPLEVALUE, &mut pmax), 0);
        assert_eq!(TIFFSetField(tif, TIFFTAG_SMINSAMPLEVALUE, 5.0_f64), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_SMAXSAMPLEVALUE, 200.0_f64), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_PERSAMPLE, 1_i32), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_SMINSAMPLEVALUE, &mut pmin), 1);
        assert_eq!(TIFFGetField(tif, TIFFTAG_SMAXSAMPLEVALUE, &mut pmax), 1);
        assert_eq!(std::slice::from_raw_parts(pmin, 3), &[5.0, 5.0, 5.0]);
        assert_eq!(std::slice::from_raw_parts(pmax, 3), &[200.0, 200.0, 200.0]);
        assert_eq!(TIFFSetField(tif, TIFFTAG_PERSAMPLE, 0_i32), 1);

        // GrayResponseCurve uses `SetGetFieldType::Other` and cleanly rejects variadic access.
        assert_eq!(TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, 4_i32), 1);
        let grc = [1_u16; 16];
        assert_eq!(TIFFSetField(tif, TIFFTAG_GRAYRESPONSECURVE, grc.as_ptr()), 0);
        let mut got_grc: *const u16 = null();
        assert_eq!(TIFFGetField(tif, TIFFTAG_GRAYRESPONSECURVE, &mut got_grc), 0);

        // SByte & Byte DotRange read back via CGetField.
        assert_eq!(TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, 8_i32), 1);
        let av = LibtiffRsArgValue::default();
        let hr = &*tif;
        {
            let mut pipe_ref = hr.pipe.borrow_mut();
            let doc = pipe_ref.as_mut().unwrap().doc_mut().unwrap();
            doc.set_field(TIFFTAG_DOTRANGE, TagValue::Byte(vec![2, 250]))
                .unwrap();
        }
        let (mut dr0, mut dr1) = (0_u16, 0_u16);
        assert_eq!(TIFFGetField(tif, TIFFTAG_DOTRANGE, &mut dr0, &mut dr1), 1);
        assert_eq!((dr0, dr1), (2, 250));

        // Non-NUL Ascii stored in doc gets NUL-padded on read.
        {
            let mut pipe_ref = hr.pipe.borrow_mut();
            let doc = pipe_ref.as_mut().unwrap().doc_mut().unwrap();
            doc.set_field(TIFFTAG_ARTIST, TagValue::Ascii(b"NoNul".to_vec()))
                .unwrap();
            doc.set_field(TIFFTAG_SUBIFD, TagValue::Long(vec![1234]))
                .unwrap();
        }
        let mut art_ptr: *const c_char = null();
        assert_eq!(TIFFGetField(tif, TIFFTAG_ARTIST, &mut art_ptr), 1);
        assert_eq!(CStr::from_ptr(art_ptr).to_str().unwrap(), "NoNul");
        let (mut sc16, mut sptr) = (0_u16, null::<u64>());
        assert_eq!(TIFFGetField(tif, TIFFTAG_SUBIFD, &mut sc16, &mut sptr), 1);
        assert_eq!((sc16, *sptr), (1, 1234));

        // Verify extract_first_* and overflow helpers directly.
        assert_eq!(extract_first_u64(&TagValue::SByte(vec![-1])), Some(u64::MAX));
        assert_eq!(extract_first_u64(&TagValue::SShort(vec![-2])), Some(u64::MAX - 1));
        assert_eq!(extract_first_u64(&TagValue::SLong(vec![-3])), Some(u64::MAX - 2));
        assert_eq!(extract_first_u64(&TagValue::SLong8(vec![-4])), Some(u64::MAX - 3));
        assert!(extract_first_u64(&TagValue::Ascii(vec![0])).is_none());
        assert_eq!(extract_first_i64(&TagValue::Byte(vec![7])), Some(7));
        assert_eq!(extract_first_i64(&TagValue::Short(vec![8])), Some(8));
        assert_eq!(extract_first_i64(&TagValue::Long(vec![9])), Some(9));
        assert_eq!(extract_first_i64(&TagValue::Long8(vec![10])), Some(10));
        assert!(extract_first_i64(&TagValue::Ascii(vec![0])).is_none());
        assert!(extract_f64_vec(&TagValue::Ascii(vec![0])).is_none());
        assert!(raw_ptr_to_tag_value(TiffDataType::Long, usize::MAX, &av as *const _ as *const c_void).is_none());
        assert!(double_to_rational(f64::NAN).is_none());
        assert!(double_to_srational(f64::INFINITY).is_none());
        let _ = av;
    }
}

#[test]
fn test_stage6b_remaining_branch_coverage() {
    let _dg = diag_handler_lock();
    // 1. `field_count_to_c` Spp and Variable32 variants.
    assert_eq!(field_count_to_c(FieldCount::Spp), -2);
    assert_eq!(field_count_to_c(FieldCount::Variable32), -3);

    // 2. `TIFFMergeFieldInfo` descriptor validation errors inside & outside extender hook.
    {
        unsafe extern "C-unwind" fn bad_desc_extender(tif: *mut TiffHandle) {
            let nm = c_str_lit("BadReadCount");
            let bad_fi = CTiffFieldInfo {
                field_tag: 65351,
                field_readcount: 0,
                field_writecount: 1,
                field_type: 4, // LONG
                field_bit: 65, // FIELD_CUSTOM (non-ignore with 0 readcount triggers error)
                field_oktochange: 1,
                field_passcount: 0,
                field_name: nm.as_ptr().cast_mut(),
            };
            // SAFETY: Valid handle and descriptor inside active extender callback.
            assert_eq!(unsafe { TIFFMergeFieldInfo(tif, &bad_fi, 1) }, -1);
        }
        // SAFETY: Serialized by `extender_lock()`.
        let prev = unsafe { TIFFSetTagExtender(Some(bad_desc_extender)) };
        let h = HandleBox::open_write("w");
        let tif = h.as_ptr();
        let slot = Arc::new(AtomicUsize::new(tif as usize));
        {
            // SAFETY: `tif` owns live `TiffHandle`.
            let hr = unsafe { &*tif };
            let mut p = hr.pipe.borrow_mut();
            let d = p.as_mut().unwrap().doc_mut().unwrap();
            d.set_doc_tag_extender(Some(make_c_doc_tag_extender(slot)));
            d.default_directory().unwrap();
        }
        // SAFETY: Restores previous global extender.
        unsafe { TIFFSetTagExtender(prev) };

        let nm = c_str_lit("BadReadCountOutside");
        let bad_fi = CTiffFieldInfo {
            field_tag: 65352,
            field_readcount: 0,
            field_writecount: 1,
            field_type: 4,
            field_bit: 65,
            field_oktochange: 1,
            field_passcount: 0,
            field_name: nm.as_ptr().cast_mut(),
        };
        // SAFETY: Valid handle and descriptor outside extender hook.
        assert_eq!(unsafe { TIFFMergeFieldInfo(tif, &bad_fi, 1) }, -1);
    }

    // 3. Rational denominator limit, SRational i32 overflow, array helper edge cases.
    let (p_num, p_den) = double_to_rational(std::f64::consts::PI).expect("pi converges");
    assert!(p_den <= 1_000_000 && p_num > 3 * p_den);
    assert!(double_to_srational(2_500_000_000.0).is_none());
    let sr_overflow = f64s_to_tag_value(TiffDataType::Srational, &[2_500_000_000.0], false);
    assert!(matches!(sr_overflow, TagValue::Double(_)));

    let dummy_desc = FieldDescriptor {
        tag: 65360,
        read_count: FieldCount::Variable16,
        write_count: FieldCount::Variable16,
        field_type: TiffDataType::Long,
        field_bit: 65,
        ok_to_change: true,
        pass_count: true,
        name: std::borrow::Cow::Borrowed("Dummy"),
        is_anonymous: false,
        set_get_type: SetGetFieldType::C16Uint32,
        sub_fields: None,
    };
    let sentinel: u64 = 1;
    let non_null = (&sentinel as *const u64).cast::<c_void>();
    assert!(c_array_to_tag_value(&dummy_desc, 999, 1, non_null).is_err());
    assert!(c_array_to_tag_value(&dummy_desc, LRS_ELEM_U64, usize::MAX / 2, non_null).is_err());

    let mut arena = crate::handle::DirScratchArena::new();
    let (cnt_b, ptr_b) =
        tag_value_into_arena(&mut arena, 65361, &TagValue::Byte(b"abc".to_vec()), LRS_ELEM_ASCII)
            .expect("byte ascii");
    assert_eq!(cnt_b, 4);
    assert!(!ptr_b.is_null());
    let (cnt_u16, ptr_u16) =
        tag_value_into_arena(&mut arena, 65362, &TagValue::Byte(vec![7, 9]), LRS_ELEM_U16)
            .expect("byte to u16");
    assert_eq!(cnt_u16, 2);
    // SAFETY: `ptr_u16` holds 2 `u16` values allocated in `arena`.
    assert_eq!(unsafe { std::slice::from_raw_parts(ptr_u16.cast::<u16>(), 2) }, &[7, 9]);
    assert!(tag_value_into_arena(&mut arena, 65363, &TagValue::Float(vec![1.0]), LRS_ELEM_ASCII).is_none());
    assert!(tag_value_into_arena(&mut arena, 65364, &TagValue::Ascii(vec![0]), LRS_ELEM_FLOAT).is_none());
    assert!(tag_value_into_arena(&mut arena, 65365, &TagValue::Ascii(vec![0]), LRS_ELEM_DOUBLE).is_none());

    assert_eq!(tag_value_to_u64s(&TagValue::Long8(vec![11, 22])), Some(vec![11, 22]));
    assert_eq!(tag_value_to_u64s(&TagValue::Short(vec![3, 4])), Some(vec![3, 4]));
    assert!(tag_value_to_u64s(&TagValue::Ascii(vec![0])).is_none());

    // 4. Null TransferFunction, InkNames with preset NumberOfInks, defaulted striles/matteing,
    // and direct `populate_get_res` mismatch paths.
    let h = HandleBox::open_write("w");
    let tif = h.as_ptr();
    // SAFETY: `tif` is a live writable handle.
    unsafe {
        assert_eq!(TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, 8_i32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, 1_i32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_TRANSFERFUNCTION, null::<u16>()), 0);
        assert_eq!(TIFFSetField(tif, TIFFTAG_NUMBEROFINKS, 2_u32), 1);
        let mut inks = b"red\0".to_vec();
        inks.extend_from_slice(b"blu\0");
        assert_eq!(TIFFSetField(tif, TIFFTAG_INKNAMES, inks.len() as c_int, inks.as_ptr()), 1);

        let mut offs = null::<u64>();
        assert_eq!(TIFFGetFieldDefaulted(tif, TIFFTAG_STRIPOFFSETS, &mut offs), 0);
        let mut matte = 99_u16;
        assert_eq!(TIFFGetFieldDefaulted(tif, TIFFTAG_MATTEING, &mut matte), 1);
        assert_eq!(matte, 0);

        let hr = &*tif;
        let bad_tv = TagValue::Ascii(vec![0]);
        let empty_f = TagValue::Double(Vec::new());
        let mk = |kind, elem_kind| LibtiffRsFieldPlan {
            kind,
            expected_count: 1,
            elem_kind,
        };
        assert!(populate_get_res(hr, 256, false, mk(LRS_ARG_U32, LRS_ELEM_U32), bad_tv.clone()).is_none());
        assert!(populate_get_res(hr, 256, false, mk(LRS_ARG_I32, LRS_ELEM_I32), bad_tv.clone()).is_none());
        assert!(populate_get_res(hr, 282, false, mk(LRS_ARG_FLOAT, LRS_ELEM_FLOAT), bad_tv.clone()).is_none());
        assert!(populate_get_res(hr, 282, false, mk(LRS_ARG_FLOAT, LRS_ELEM_FLOAT), empty_f).is_none());
        assert!(populate_get_res(hr, 270, false, mk(LRS_ARG_ASCII, LRS_ELEM_ASCII), TagValue::Short(vec![1])).is_none());
        assert!(populate_get_res(hr, 321, false, mk(LRS_ARG_U16_PAIR, LRS_ELEM_U16), bad_tv.clone()).is_none());
        assert!(populate_get_res(hr, 320, false, mk(LRS_ARG_COLORMAP, LRS_ELEM_U16), bad_tv.clone()).is_none());
        assert!(populate_get_res(hr, 320, false, mk(LRS_ARG_COLORMAP, LRS_ELEM_U16), TagValue::Short(vec![1, 2, 3, 4])).is_none());
        assert!(populate_get_res(hr, 301, false, mk(LRS_ARG_TRANSFERFUNC, LRS_ELEM_U16), bad_tv.clone()).is_none());
        assert!(populate_get_res(hr, 301, false, mk(LRS_ARG_TRANSFERFUNC, LRS_ELEM_U16), TagValue::Short(vec![1])).is_none());
        assert!(populate_get_res(hr, 340, false, mk(LRS_ARG_SAMPLE_EXTREME_ARRAY, LRS_ELEM_DOUBLE), bad_tv.clone()).is_none());
        assert!(populate_get_res(hr, 65360, false, mk(LRS_ARG_C16_ARRAY, LRS_ELEM_U32), bad_tv).is_none());
        assert!(populate_get_res(hr, 256, false, mk(999, 0), TagValue::Short(vec![1])).is_none());
    }

    // 5. BigTIFF ("w8") strile read back via `TIFFGetField` + corrupted `"rO"` strile error path.
    let big_bytes: Vec<u8> = {
        let backing = SharedMemIo::new("big.tif");
        let pipe = TiffPipeline::open(Box::new(backing.clone()), "w8").unwrap();
        let h_big = HandleBox::from_pipeline(Some(pipe), "big.tif", 2);
        let tb = h_big.as_ptr();
        // SAFETY: `tb` is a live writable BigTIFF handle.
        unsafe {
            assert_eq!(TIFFSetField(tb, TIFFTAG_IMAGEWIDTH, 4_u32), 1);
            assert_eq!(TIFFSetField(tb, TIFFTAG_IMAGELENGTH, 2_u32), 1);
            assert_eq!(TIFFSetField(tb, TIFFTAG_BITSPERSAMPLE, 8_i32), 1);
            assert_eq!(TIFFSetField(tb, TIFFTAG_SAMPLESPERPIXEL, 1_i32), 1);
            assert_eq!(TIFFSetField(tb, TIFFTAG_ROWSPERSTRIP, 2_u32), 1);
            assert_eq!(TIFFSetField(tb, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_NONE)), 1);
            assert_eq!(TIFFSetField(tb, TIFFTAG_PHOTOMETRIC, c_int::from(PHOTOMETRIC_MINISBLACK)), 1);
            let hr = &*tb;
            let mut pipe_ref = hr.pipe.borrow_mut();
            let pipe = pipe_ref.as_mut().unwrap();
            pipe.write_encoded_strip(0, &[10_u8; 8]).unwrap();
            pipe.write_directory().unwrap();
        }
        drop(h_big);
        backing.bytes()
    };
    let h_big_r = HandleBox::open_mem(big_bytes, "r");
    // SAFETY: `h_big_r` is a valid opened BigTIFF handle with 1 strip.
    unsafe {
        let mut offs = null::<u64>();
        let mut bcs = null::<u64>();
        assert_eq!(TIFFGetField(h_big_r.as_ptr(), TIFFTAG_STRIPOFFSETS, &mut offs), 1);
        assert_eq!(TIFFGetField(h_big_r.as_ptr(), TIFFTAG_STRIPBYTECOUNTS, &mut bcs), 1);
        assert!(*offs > 0 && *bcs == 8);
    }

    // Minimal Classic LE TIFF with StripOffsets pointing way past EOF (triggers `"rO"` strile Err).
    let mut bad_tiff = Vec::new();
    bad_tiff.extend_from_slice(b"II\x2a\x00\x08\x00\x00\x00");
    let entries: &[(u16, u16, u32, u32)] = &[
        (256, 4, 1, 4),          // ImageWidth = 4
        (257, 4, 1, 200),        // ImageLength = 200 strips
        (258, 3, 1, 8),          // BitsPerSample = 8
        (273, 4, 200, 0x010000), // StripOffsets count=200 at bogus offset 0x10000
        (278, 4, 1, 1),          // RowsPerStrip = 1
        (279, 4, 200, 0x010000), // StripByteCounts count=200 at bogus offset 0x10000
    ];
    bad_tiff.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for &(tag, ty, cnt, val) in entries {
        bad_tiff.extend_from_slice(&tag.to_le_bytes());
        bad_tiff.extend_from_slice(&ty.to_le_bytes());
        bad_tiff.extend_from_slice(&cnt.to_le_bytes());
        bad_tiff.extend_from_slice(&val.to_le_bytes());
    }
    bad_tiff.extend_from_slice(&0_u32.to_le_bytes());
    let h_bad_strile = HandleBox::open_mem(bad_tiff, "rO");
    // SAFETY: `h_bad_strile` is a live opened handle testing lazy strile error handling.
    unsafe {
        let mut offs = null::<u64>();
        assert_eq!(TIFFGetField(h_bad_strile.as_ptr(), TIFFTAG_STRIPOFFSETS, &mut offs), 0);
    }
}

#[test]
fn test_wave6d1_tag_parity_validation_caching_and_isolation() {
    let _dg = diag_handler_lock();

    // 1. `P0 #1`: 3-sample TransferFunction given 1 table replicates `p0 == p1 == p2`, and
    //    `#13`: BitsPerSample == 0 or > 16 is rejected safely without shift UB.
    let h_tf = HandleBox::open_write("w");
    let t_tf = h_tf.as_ptr();
    // SAFETY: Valid live handle `t_tf`.
    unsafe {
        assert_eq!(TIFFSetField(t_tf, TIFFTAG_BITSPERSAMPLE, 4_i32), 1);
        assert_eq!(TIFFSetField(t_tf, TIFFTAG_SAMPLESPERPIXEL, 3_i32), 1);
        let one_tbl = vec![123_u16; 16];
        {
            let hr = &*t_tf;
            let mut pipe_ref = hr.pipe.borrow_mut();
            pipe_ref
                .as_mut()
                .unwrap()
                .set_field(TIFFTAG_TRANSFERFUNCTION, TagValue::Short(one_tbl.clone()))
                .unwrap();
        }
        let (mut p0, mut p1, mut p2) = (null::<u16>(), null::<u16>(), null::<u16>());
        assert_eq!(TIFFGetField(t_tf, TIFFTAG_TRANSFERFUNCTION, &mut p0, &mut p1, &mut p2), 1);
        assert!(!p0.is_null() && p1 == p0 && p2 == p0);
        assert_eq!(std::slice::from_raw_parts(p0, 16), &one_tbl[..]);

        assert_eq!(TIFFSetField(t_tf, TIFFTAG_BITSPERSAMPLE, 0_i32), 1);
        assert_eq!(TIFFSetField(t_tf, TIFFTAG_TRANSFERFUNCTION, one_tbl.as_ptr(), one_tbl.as_ptr(), one_tbl.as_ptr()), 0);
        assert_eq!(TIFFSetField(t_tf, TIFFTAG_BITSPERSAMPLE, 17_i32), 1);
        assert_eq!(TIFFSetField(t_tf, TIFFTAG_COLORMAP, one_tbl.as_ptr(), one_tbl.as_ptr(), one_tbl.as_ptr()), 0);
    }

    // 2. `P0 #2` + `#12` + `F1` + `F3` + `F4` + `F20` + `F21`: persample isolation, per-tag arena,
    //    `OkToChangeTag`, bad scalar validations, `PREDICTOR` missing plugin, `FAXFILLFUNC`, `SGILOGDATAFMT`.
    let h1 = HandleBox::open_write("w");
    let h2 = HandleBox::open_write("w");
    let tif1 = h1.as_ptr();
    let tif2 = h2.as_ptr();
    unsafe extern "C-unwind" fn dummy_fax_fill(_buf: *mut u8, _runs: *mut u32, _erun: *mut u32, _lastx: u32) {}
    // SAFETY: Valid handles `tif1` and `tif2`.
    unsafe {
        assert_eq!(TIFFSetField(tif1, TIFFTAG_PERSAMPLE, 1_i32), 1);
        assert!(!(*tif2).persample.get());
        assert_eq!(TIFFSetField(tif1, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_NONE)), 1);
        let mut pred_def = 99_u16;
        assert_eq!(TIFFGetFieldDefaulted(tif1, TIFFTAG_PREDICTOR, &mut pred_def), 0);
        assert_eq!(pred_def, 0);

        // Bad value validations (`F4`).
        assert_eq!(TIFFSetField(tif1, TIFFTAG_ORIENTATION, 9_i32), 0);
        assert_eq!(TIFFSetField(tif1, TIFFTAG_FILLORDER, 3_i32), 0);
        assert_eq!(TIFFSetField(tif1, TIFFTAG_SAMPLESPERPIXEL, 0_i32), 0);
        assert_eq!(TIFFSetField(tif1, TIFFTAG_PLANARCONFIG, 3_i32), 0);
        assert_eq!(TIFFSetField(tif1, TIFFTAG_RESOLUTIONUNIT, 9_i32), 0);
        assert_eq!(TIFFSetField(tif1, TIFFTAG_SAMPLEFORMAT, 9_i32), 0);
        assert_eq!(TIFFSetField(tif1, TIFFTAG_ROWSPERSTRIP, 0_u32), 0);
        assert_eq!(TIFFSetField(tif1, TIFFTAG_TILEWIDTH, 10_u32), 0);
        assert_eq!(TIFFSetField(tif1, TIFFTAG_TILEDEPTH, 0_u32), 0);
        assert_eq!(TIFFSetField(tif1, TIFFTAG_XRESOLUTION, f64::NAN), 0);
        assert_eq!(TIFFSetField(tif1, TIFFTAG_SAMPLESPERPIXEL, 1_i32), 1);
        let xs = [1_u16];
        assert_eq!(TIFFSetField(tif1, TIFFTAG_EXTRASAMPLES, 1_i32, xs.as_ptr()), 0);

        // Per-tag arena isolation: mutating `Software` does not invalidate `ImageDescription` pointer (`#12`).
        assert_eq!(TIFFSetField(tif1, TIFFTAG_IMAGEDESCRIPTION, c_str_lit("descA").as_ptr()), 1);
        assert_eq!(TIFFSetField(tif1, TIFFTAG_SOFTWARE, c_str_lit("swB").as_ptr()), 1);
        let mut p_desc: *const c_char = null();
        assert_eq!(TIFFGetField(tif1, TIFFTAG_IMAGEDESCRIPTION, &mut p_desc), 1);
        assert_eq!(TIFFSetField(tif1, TIFFTAG_SOFTWARE, c_str_lit("swB2").as_ptr()), 1);
        assert_eq!(CStr::from_ptr(p_desc).to_str().unwrap(), "descA");

        // Pseudo-tag defaults (`-1` for SGILOG/PIXARLOG before explicit set) & `FAXFILLFUNC`.
        assert_eq!(TIFFSetField(tif1, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_SGILOG)), 1);
        let mut sfmt = 0_i32;
        assert_eq!(TIFFGetField(tif1, TIFFTAG_SGILOGDATAFMT, &mut sfmt), 1);
        assert_eq!(sfmt, -1);
        assert_eq!(TIFFSetField(tif1, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_PIXARLOG)), 1);
        let mut pfmt = 0_i32;
        assert_eq!(TIFFGetField(tif1, TIFFTAG_PIXARLOGDATAFMT, &mut pfmt), 1);
        assert_eq!(pfmt, -1);
        assert_eq!(TIFFSetField(tif1, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_CCITTFAX3)), 1);
        assert_eq!(TIFFSetField(tif1, TIFFTAG_FAXFILLFUNC, dummy_fax_fill as *const c_void), 1);
        let mut got_ff: *const c_void = null();
        assert_eq!(TIFFGetField(tif1, TIFFTAG_FAXFILLFUNC, &mut got_ff), 1);
        assert_eq!(got_ff as usize, dummy_fax_fill as *const c_void as usize);

        // ClassicTIFF `LONG8` > u32::MAX rejected (`F4`).
        let n_u64 = c_str_lit("ClassicLong8");
        let fi_u64 = make_field_info(65410, 1, 1, TiffDataType::Long8, 1, 0, &n_u64);
        assert_eq!(TIFFMergeFieldInfo(tif1, &fi_u64, 1), 0);
        assert_eq!(TIFFSetField(tif1, 65410, 0x1_0000_0001_u64), 0);
    }

    // 3. `F3` (`OkToChangeTag` after writing begins) + `#7` (cached strile array reuse & cumulated limit).
    let bytes = build_written_tiff(false, false, 2);
    let mut mem = MemoryIo::new("write_lock.tif");
    mem.write_at(0, &bytes).unwrap();
    let pipe = TiffPipeline::open(Box::new(SharedMemIo::new("wlock.tif")), "w").unwrap();
    let h_w = HandleBox::from_pipeline(Some(pipe), "wlock.tif", 2);
    let tw = h_w.as_ptr();
    // SAFETY: `tw` is valid.
    unsafe {
        assert_eq!(TIFFSetField(tw, TIFFTAG_IMAGEWIDTH, 4_u32), 1);
        assert_eq!(TIFFSetField(tw, TIFFTAG_IMAGELENGTH, 2_u32), 1);
        assert_eq!(TIFFSetField(tw, TIFFTAG_BITSPERSAMPLE, 8_i32), 1);
        assert_eq!(TIFFSetField(tw, TIFFTAG_SAMPLESPERPIXEL, 1_i32), 1);
        assert_eq!(TIFFSetField(tw, TIFFTAG_ROWSPERSTRIP, 2_u32), 1);
        assert_eq!(crate::io_ffi::TIFFWriteScanline(tw, [1_u8, 2, 3, 4].as_ptr().cast_mut().cast(), 0, 0), 1);
        // Once writing starts (`been_writing == true`), `ImageWidth` cannot change, while `ImageLength` can (`F3`).
        assert_eq!(TIFFSetField(tw, TIFFTAG_IMAGEWIDTH, 8_u32), 0);
        assert_eq!(TIFFSetField(tw, TIFFTAG_IMAGELENGTH, 4_u32), 1);
    }

    let h_r1 = HandleBox::open_mem(bytes.clone(), "r");
    // SAFETY: Repeated `TIFFGetField(TIFFTAG_STRIPOFFSETS)` returns identical cached arena pointer (`F4`).
    unsafe {
        let mut p_first = null::<u64>();
        let mut p_second = null::<u64>();
        assert_eq!(TIFFGetField(h_r1.as_ptr(), TIFFTAG_STRIPOFFSETS, &mut p_first), 1);
        assert_eq!(TIFFGetField(h_r1.as_ptr(), TIFFTAG_STRIPOFFSETS, &mut p_second), 1);
        assert_eq!(p_first, p_second);
    }

    // Tight `max_cumulated_mem_alloc` rejects caching strile arrays on `TIFFGetField`.
    let lim_opts = tiff_core::alloc::OpenOptions {
        max_cumulated_mem_alloc: 8192,
        ..Default::default()
    };
    let mem_lim = SharedMemIo::new("lim.tif");
    mem_lim.0.lock().unwrap().write_at(0, &bytes).unwrap();
    let mut p_lim = TiffPipeline::open_with_options(
        Box::new(mem_lim),
        "r",
        lim_opts,
        Arc::new(crate::handle::CapiDiagnosticHandler::new(
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
            HandleOpenOpts::default(),
        )),
        tiff_codecs::registry::CodecRegistry::default_registry().clone(),
    )
    .expect("open lim");
    while p_lim.tracker_mut().record_alloc(8, "fill").is_ok() {}
    let h_lim = HandleBox::from_pipeline(Some(p_lim), "lim.tif", 0);
    // SAFETY: `h_lim` is valid; strile cache allocation exceeds remaining `max_cumulated_mem_alloc` budget.
    unsafe {
        let mut p_offs = null::<u64>();
        assert_eq!(TIFFGetField(h_lim.as_ptr(), TIFFTAG_STRIPOFFSETS, &mut p_offs), 0);
    }

    // 4. Re-entrancy guards on `TIFFUnsetField`/`TIFFMergeFieldInfo`/`_TIFFRewriteField`/`TIFFSetField`
    //    and `TIFFGetTagListCount`/`TIFFGetTagListEntry` during active extender hook (`#10`), plus
    //    `OkToChangeTag` special `DOTRANGE` while writing (`F3`).
    unsafe extern "C-unwind" fn tag_list_extender(tif: *mut TiffHandle) {
        // SAFETY: Active extender hook guarantees valid `tif` without borrowing `pipe`.
        unsafe {
            assert_eq!(TIFFGetTagListCount(tif), 0);
            assert_eq!(TIFFGetTagListEntry(tif, 0), u32::MAX);
        }
    }
    struct ExtenderGuard(crate::handle::TIFFExtendProc);
    impl Drop for ExtenderGuard {
        fn drop(&mut self) {
            // SAFETY: Restores prior global tag extender on scope exit.
            let _ = unsafe { TIFFSetTagExtender(self.0) };
        }
    }
    // SAFETY: Protected by `diag_handler_lock()`.
    let _ext_guard = ExtenderGuard(unsafe { TIFFSetTagExtender(Some(tag_list_extender)) });
    let h_re = HandleBox::open_write("w");
    let tr = h_re.as_ptr();
    {
        let mut reg = tiff_io::field::FieldRegistry::standard();
        let ident = tiff_io::DocIdentity {
            name: "ext.tif".into(),
            mode: tiff_io::OpenMode::parse("w").unwrap(),
            clientdata_token: 0,
        };
        let slot = Arc::new(AtomicUsize::new(tr as usize));
        let ext_cb = make_c_doc_tag_extender(slot);
        ext_cb(&mut reg, &ident).unwrap();
    }
    drop(_ext_guard);

    // SAFETY: `tr` is a valid live handle.
    unsafe {
        assert_eq!(TIFFSetField(tr, TIFFTAG_IMAGEWIDTH, 4_u32), 1);
        assert_eq!(TIFFSetField(tr, TIFFTAG_IMAGELENGTH, 2_u32), 1);
        assert_eq!(TIFFSetField(tr, TIFFTAG_BITSPERSAMPLE, 8_i32), 1);
        assert_eq!(TIFFSetField(tr, TIFFTAG_SAMPLESPERPIXEL, 1_i32), 1);
        assert_eq!(TIFFSetField(tr, TIFFTAG_ROWSPERSTRIP, 2_u32), 1);
        assert_eq!(crate::io_ffi::TIFFWriteScanline(tr, [1_u8, 2, 3, 4].as_ptr().cast_mut().cast(), 0, 0), 1);
        assert_eq!(TIFFSetField(tr, TIFFTAG_DOTRANGE, 0_i32, 255_i32), 0);
        assert_eq!(TIFFSetField(tr, TIFFTAG_MATTEING, 1_i32), 0);

        let _held = (*tr).pipe.borrow_mut();
        assert_eq!(TIFFUnsetField(tr, TIFFTAG_SOFTWARE), 0);
        let nm = c_str_lit("ReentTag");
        let fi = make_field_info(65411, 1, 1, TiffDataType::Long, 1, 0, &nm);
        assert_eq!(TIFFMergeFieldInfo(tr, &fi, 1), -1);
        let mut one = 1_u32;
        assert_eq!(_TIFFRewriteField(tr, 256, 4, 1, (&raw mut one).cast()), 0);
        assert_eq!(TIFFSetField(tr, TIFFTAG_ORIENTATION, 1_i32), 0);
        assert_eq!(TIFFSetField(tr, TIFFTAG_MATTEING, 1_i32), 0);
        assert_eq!(TIFFGetTagListCount(tr), 0);
        assert_eq!(TIFFGetTagListEntry(tr, 0), u32::MAX);
        assert_eq!(libtiff_rs_vget_field_precheck(tr, TIFFTAG_ORIENTATION), 0);
        let (mut pout, mut plen) = (null_mut::<c_char>(), 0_usize);
        assert_eq!(libtiff_rs_format_printdir(tr, 0, &mut pout, &mut plen), 0);
    }
}

#[test]
fn test_wave6d1_tag_coverage_edges() {
    use tiff_core::tags::{EXTRASAMPLE_ASSOCALPHA, SAMPLEFORMAT_INT, SAMPLEFORMAT_VOID};
    let _dg = diag_handler_lock();

    // 1. Read-only `TileWidth % 16 != 0` warning, wrong strile tag (`TILEOFFSETS` on stripped),
    //    `TIFFGetField(DATATYPE)` non-defaulted, `MATTEING == 0` / unset, and `ZSTD_LEVEL` warning.
    let bytes = build_written_tiff(false, false, 1);
    let h_r = HandleBox::open_mem(bytes.clone(), "r");
    let rtif = h_r.as_ptr();
    // SAFETY: `rtif` is valid.
    unsafe {
        let mut offs_bad: *const u64 = null();
        assert_eq!(TIFFGetField(rtif, TIFFTAG_TILEOFFSETS, &mut offs_bad), 0);
        assert_eq!(libtiff_rs_vget_field_precheck(null_mut(), TIFFTAG_IMAGEWIDTH), 0);
        assert_eq!(libtiff_rs_vget_field_precheck(rtif, TIFFTAG_STRIPOFFSETS), 1);
        assert_eq!(libtiff_rs_vget_field_precheck(rtif, TIFFTAG_STRIPBYTECOUNTS), 1);
        assert_eq!(TIFFSetField(rtif, TIFFTAG_TILEWIDTH, 10_u32), 1);
        assert_eq!(TIFFSetField(rtif, TIFFTAG_TILEWIDTH, 0_u32), 0);
        assert_eq!(TIFFUnsetField(rtif, TIFFTAG_TILEWIDTH), 1);

        let mut dt = 99_u16;
        assert_eq!(TIFFGetField(rtif, TIFFTAG_DATATYPE, &mut dt), 0);
        assert_eq!(TIFFSetField(rtif, TIFFTAG_SAMPLEFORMAT, c_int::from(SAMPLEFORMAT_UINT)), 1);
        assert_eq!(TIFFGetField(rtif, TIFFTAG_DATATYPE, &mut dt), 1);
        assert_eq!(dt, DATATYPE_UINT);
        assert_eq!(TIFFSetField(rtif, TIFFTAG_SAMPLEFORMAT, c_int::from(SAMPLEFORMAT_INT)), 1);
        assert_eq!(TIFFGetField(rtif, TIFFTAG_DATATYPE, &mut dt), 1);
        assert_eq!(dt, DATATYPE_INT);
        assert_eq!(TIFFSetField(rtif, TIFFTAG_SAMPLEFORMAT, c_int::from(SAMPLEFORMAT_IEEEFP)), 1);
        assert_eq!(TIFFGetField(rtif, TIFFTAG_DATATYPE, &mut dt), 1);
        assert_eq!(dt, DATATYPE_IEEEFP);
        assert_eq!(TIFFSetField(rtif, TIFFTAG_SAMPLEFORMAT, c_int::from(SAMPLEFORMAT_VOID)), 1);
        assert_eq!(TIFFGetField(rtif, TIFFTAG_DATATYPE, &mut dt), 1);
        assert_eq!(dt, DATATYPE_VOID);

        assert_eq!(TIFFUnsetField(rtif, 999_999), 0);
        let mut m = 0_u16;
        assert_eq!(TIFFGetField(rtif, TIFFTAG_MATTEING, &mut m), 0);
        assert_eq!(TIFFSetField(rtif, TIFFTAG_MATTEING, 0_i32), 1);
        assert_eq!(TIFFSetField(rtif, TIFFTAG_MATTEING, 1_i32), 1);
        assert_eq!(TIFFGetField(rtif, TIFFTAG_MATTEING, &mut m), 1);
        assert_eq!(m, 1);

        // Cache `STRIPOFFSETS`, then test `_TIFFRewriteField` / `TIFFUnsetField` invalidation + `NOTYPE`.
        let mut p_so: *const u64 = null();
        assert_eq!(TIFFGetField(rtif, TIFFTAG_STRIPOFFSETS, &mut p_so), 1);
        assert!(!p_so.is_null());
        let mut one = 1_u32;
        assert_eq!(_TIFFRewriteField(rtif, TIFFTAG_IMAGEWIDTH as u16, 0, 1, (&raw mut one).cast()), 0);
        assert_eq!(
            _TIFFRewriteField(rtif, TIFFTAG_ROWSPERSTRIP as u16, 4, 1, (&raw mut one).cast()),
            0
        );
        let h_rp = HandleBox::open_mem(bytes.clone(), "r+");
        let rptif = h_rp.as_ptr();
        let mut p_rp: *const u64 = null();
        assert_eq!(TIFFGetField(rptif, TIFFTAG_STRIPOFFSETS, &mut p_rp), 1);
        assert_eq!(
            _TIFFRewriteField(rptif, TIFFTAG_ROWSPERSTRIP as u16, 4, 1, (&raw mut one).cast()),
            1
        );
    }

    // 2. Write handle: `TransferFunction` cancellation on `SamplesPerPixel` / `ExtraSamples` change,
    //    `999` coercion, bad `ExtraSamples` item, `SLONG8` range, deferred pseudo tags, `SMinSampleValue` 1->N,
    //    and direct `libtiff_rs_exec_set_field` edge branches.
    let hw = HandleBox::open_write("w");
    let wt = hw.as_ptr();
    // SAFETY: `wt` is valid.
    unsafe {
        assert_eq!(TIFFSetField(wt, TIFFTAG_BITSPERSAMPLE, 8_i32), 1);
        assert_eq!(TIFFSetField(wt, TIFFTAG_SAMPLESPERPIXEL, 1_i32), 1);
        let tf_one = [0_u16; 256];
        assert_eq!(TIFFSetField(wt, TIFFTAG_TRANSFERFUNCTION, tf_one.as_ptr()), 1);
        assert_eq!(TIFFSetField(wt, TIFFTAG_SAMPLESPERPIXEL, 3_i32), 1);

        let ex2 = [EXTRASAMPLE_ASSOCALPHA, EXTRASAMPLE_UNASSALPHA];
        assert_eq!(TIFFSetField(wt, TIFFTAG_EXTRASAMPLES, 2_i32, ex2.as_ptr()), 1);
        assert_eq!(TIFFSetField(wt, TIFFTAG_TRANSFERFUNCTION, tf_one.as_ptr()), 1);
        let ex999 = [999_u16];
        assert_eq!(TIFFSetField(wt, TIFFTAG_EXTRASAMPLES, 1_i32, ex999.as_ptr()), 1);
        let ex_bad = [50_u16];
        assert_eq!(TIFFSetField(wt, TIFFTAG_EXTRASAMPLES, 1_i32, ex_bad.as_ptr()), 0);

        // `SMinSampleValue` scalar expansion from 1 -> `SamplesPerPixel` when `PERSAMPLE == 1`.
        assert_eq!(TIFFSetField(wt, TIFFTAG_PERSAMPLE, 1_i32), 1);
        (*wt).pipe
            .borrow_mut()
            .as_mut()
            .unwrap()
            .set_field(TIFFTAG_SMINSAMPLEVALUE, tiff_io::tag_value::TagValue::Double(vec![1.25]))
            .unwrap();
        let mut smin_ptr = null::<f64>();
        assert_eq!(TIFFGetField(wt, TIFFTAG_SMINSAMPLEVALUE, &mut smin_ptr), 1);
        assert_eq!(*smin_ptr.add(2), 1.25);
        assert_eq!(TIFFSetField(wt, TIFFTAG_PERSAMPLE, 0_i32), 1);

        // Custom `SLONG8` tag > i32::MAX in ClassicTIFF.
        let s64_name = c_str_lit("BadSLong8");
        let fi_s64 = make_field_info(65412, 1, 1, TiffDataType::Slong8, 1, 0, &s64_name);
        assert_eq!(TIFFMergeFieldInfo(wt, &fi_s64, 1), 0);
        assert_eq!(TIFFSetField(wt, 65412, i64::MAX), 0);

        // Deferred range pseudo tags + explicit unsets for fax/sgilog/pixarlog/width.
        assert_eq!(TIFFSetField(wt, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_ZSTD)), 1);
        assert_eq!(TIFFSetField(wt, TIFFTAG_ZSTD_LEVEL, 99_i32), 1);
        let mut zlev = 0_i32;
        assert_eq!(libtiff_rs_vget_field_precheck(wt, TIFFTAG_ZSTD_LEVEL), 1);
        assert_eq!(TIFFGetField(wt, TIFFTAG_ZSTD_LEVEL, &mut zlev), 1);
        assert_eq!(zlev, 99);
        assert_eq!(TIFFSetField(wt, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_JPEG)), 1);
        assert_eq!(TIFFSetField(wt, TIFFTAG_JPEGQUALITY, -5_i32), 1);
        assert_eq!(TIFFSetField(wt, TIFFTAG_JPEGCOLORMODE, 999_i32), 0);

        let dummy_fn: *const c_void = libtiff_rs_default_vgetfield as *const c_void;
        assert_eq!(TIFFSetField(wt, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_CCITTFAX3)), 1);
        assert_eq!(TIFFSetField(wt, TIFFTAG_FAXFILLFUNC, dummy_fn), 1);
        assert_eq!(TIFFUnsetField(wt, TIFFTAG_FAXFILLFUNC), 1);
        assert_eq!(TIFFSetField(wt, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_SGILOG)), 1);
        assert_eq!(TIFFUnsetField(wt, TIFFTAG_SGILOGDATAFMT), 1);
        assert_eq!(TIFFSetField(wt, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_PIXARLOG)), 1);
        assert_eq!(TIFFUnsetField(wt, TIFFTAG_PIXARLOGDATAFMT), 1);
        assert_eq!(TIFFSetField(wt, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_NONE)), 1);
        assert_eq!(TIFFUnsetField(wt, TIFFTAG_IMAGEWIDTH), 1);
        let (mut sg_none, mut px_none, mut ff_none) = (0_i32, 0_i32, null::<c_void>());
        assert_eq!(TIFFGetField(wt, TIFFTAG_SGILOGDATAFMT, &mut sg_none), 0);
        assert_eq!(TIFFGetField(wt, TIFFTAG_PIXARLOGDATAFMT, &mut px_none), 0);
        assert_eq!(TIFFGetField(wt, TIFFTAG_FAXFILLFUNC, &mut ff_none), 0);
        let fax_none_arg = LibtiffRsArgValue {
            kind: LRS_ARG_FAXFILLFUNC,
            ..Default::default()
        };
        assert_eq!(libtiff_rs_exec_set_field(wt, TIFFTAG_FAXFILLFUNC, &fax_none_arg), 0);
        assert_eq!(TIFFSetField(wt, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_ADOBE_DEFLATE)), 1);
        let _ = TIFFSetField(wt, TIFFTAG_PREDICTOR, 99_i32);
        let _ = libtiff_rs_vget_field_precheck(wt, TIFFTAG_PREDICTOR);
        assert_eq!(TIFFSetField(wt, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_NONE)), 1);

        // Direct `libtiff_rs_exec_set_field` edge branches for `COMPRESSION`, unknown tag, wrong ExtraSamples.
        let bad_comp = LibtiffRsArgValue {
            kind: LRS_ARG_ASCII,
            ..Default::default()
        };
        assert_eq!(libtiff_rs_exec_set_field(wt, TIFFTAG_COMPRESSION, &bad_comp), 0);
        let i64_comp = LibtiffRsArgValue {
            kind: LRS_ARG_I64,
            i64_val: c_int::from(tiff_core::tags::COMPRESSION_LZW) as i64,
            ..Default::default()
        };
        assert_eq!(libtiff_rs_exec_set_field(wt, TIFFTAG_COMPRESSION, &i64_comp), 1);
        assert_eq!(libtiff_rs_exec_set_field(wt, TIFFTAG_COMPRESSION, &i64_comp), 1);
        let i64_neg_comp = LibtiffRsArgValue {
            kind: LRS_ARG_I64,
            i64_val: -1,
            ..Default::default()
        };
        assert_eq!(libtiff_rs_exec_set_field(wt, TIFFTAG_COMPRESSION, &i64_neg_comp), 0);
        assert_eq!(libtiff_rs_exec_set_field(wt, 999_999, &i64_comp), 0);
        let mut dummy_u32 = 1_u32;
        let bad_xs_arg = LibtiffRsArgValue {
            kind: LRS_ARG_C16_ARRAY,
            elem_kind: LRS_ELEM_U32,
            count: 1,
            p0: (&raw mut dummy_u32).cast(),
            ..Default::default()
        };
        assert_eq!(libtiff_rs_exec_set_field(wt, TIFFTAG_EXTRASAMPLES, &bad_xs_arg), 0);

        // Custom codec init failure rolling back an UNSET `COMPRESSION` (`unset_field`).
        unsafe extern "C-unwind" fn fail_init(_tif: *mut TiffHandle, _scheme: c_int) -> c_int {
            0
        }
        assert_eq!(TIFFUnsetField(wt, TIFFTAG_COMPRESSION), 1);
        let cname = c_str_lit("RollbackCustom");
        let reg = crate::codec_ffi::TIFFRegisterCODEC(65123, cname.as_ptr(), Some(fail_init));
        assert!(!reg.is_null());
        assert_eq!(TIFFSetField(wt, TIFFTAG_COMPRESSION, 65123_i32), 0);
        crate::codec_ffi::TIFFUnRegisterCODEC(reg);

        // Closed-handle branches (`pipe == None`) and direct edge calls.
        let mut matte0 = LibtiffRsArgValue {
            kind: LRS_ARG_MATTEING,
            u64_val: 1,
            ..Default::default()
        };
        assert_eq!(TIFFSetField(wt, TIFFTAG_SOFTWARE, null::<c_char>()), 1);
        let _taken = (*wt).pipe.borrow_mut().take();
        assert_eq!(libtiff_rs_exec_set_field(wt, TIFFTAG_MATTEING, &matte0), 0);
        matte0.kind = LRS_ARG_FAXFILLFUNC;
        assert_eq!(libtiff_rs_exec_set_field(wt, TIFFTAG_FAXFILLFUNC, &matte0), 0);
        assert_eq!(TIFFUnsetField(wt, TIFFTAG_IMAGEWIDTH), 0);
        assert_eq!(TIFFGetTagListCount(wt), 0);
        assert_eq!(TIFFGetTagListEntry(wt, 0), u32::MAX);
        assert_eq!(libtiff_rs_vget_field_precheck(wt, TIFFTAG_IMAGEWIDTH), 0);
        assert_eq!(TIFFSetField(wt, TIFFTAG_IMAGEWIDTH, 4_u32), 0);
        let mut r_out = LibtiffRsArgValue::default();
        assert_eq!(libtiff_rs_exec_get_field(wt, TIFFTAG_IMAGEWIDTH, 0, &mut r_out), 0);
        let (mut pout, mut plen) = (null_mut::<c_char>(), 0_usize);
        assert_eq!(libtiff_rs_format_printdir(wt, 0, &mut pout, &mut plen), 0);
        libtiff_rs_free_printdir_buf(null_mut(), 0);
    }

    // 3. Extender hook re-entrancy (`lookup_descriptor`/`lookup_descriptor_by_name`, `TIFFUnsetField`,
    //    `TIFFSetField` error inside extender), `field_cache`/`dir_arena` borrow contention,
    //    `TIFF_IFD`/`Undefined`/`Byte`/`Rational`/`SRational` variants, and `TIFFPrintDirectory` buffer helper.
    unsafe extern "C-unwind" fn nested_ext_ops(tif: *mut TiffHandle) {
        // SAFETY: Active extender hook provides valid `tif`.
        unsafe {
            assert!(TIFFFieldWithTag(null_mut(), TIFFTAG_IMAGEWIDTH).is_null());
            assert!(TIFFFieldWithName(null_mut(), c"ImageWidth".as_ptr()).is_null());
            assert_eq!(_TIFFRewriteField(null_mut(), 256, 4, 1, null_mut()), 0);
            assert_eq!(TIFFMergeFieldInfo(null_mut(), null(), 0), -1);
            assert!(!TIFFFieldWithTag(tif, TIFFTAG_IMAGEWIDTH).is_null());
            assert!(!TIFFFieldWithName(tif, c"ImageWidth".as_ptr()).is_null());
            assert_eq!(libtiff_rs_vget_field_precheck(tif, TIFFTAG_ORIENTATION), 0);
            assert_eq!(TIFFUnsetField(tif, TIFFTAG_SOFTWARE), 0);
            assert_eq!(TIFFSetField(tif, TIFFTAG_ORIENTATION, 1_i32), 0);
            let _fc_ext = (*tif).field_cache.borrow_mut();
            let nm_ec = c_str_lit("ExtFcContend");
            let fi_ec = make_field_info(65425, 1, 1, TiffDataType::Long, 65, 0, &nm_ec);
            assert_eq!(TIFFMergeFieldInfo(tif, &fi_ec, 1), 0);
        }
    }
    struct ExtGuard(crate::handle::TIFFExtendProc);
    impl Drop for ExtGuard {
        fn drop(&mut self) {
            // SAFETY: Restores prior tag extender on exit.
            let _ = unsafe { TIFFSetTagExtender(self.0) };
        }
    }
    // SAFETY: Global extender serialized by `diag_handler_lock()`.
    let _ext_guard = ExtGuard(unsafe { TIFFSetTagExtender(Some(nested_ext_ops)) });
    let h_ext = HandleBox::open_write("w");
    let te = h_ext.as_ptr();
    {
        // SAFETY: Valid `TiffHandle`.
        let hr = unsafe { &*te };
        let slot = Arc::new(AtomicUsize::new(te as usize));
        let mut p = hr.pipe.borrow_mut();
        let d = p.as_mut().unwrap().doc_mut().unwrap();
        d.set_doc_tag_extender(Some(make_c_doc_tag_extender(slot)));
        d.default_directory().unwrap();
    }
    drop(_ext_guard);

    // SAFETY: `te` is valid; cover `IFD`/`Undefined`/`Byte`/zero-denom rational, printdir, and `dir_arena` contention.
    unsafe {
        let ifd_nm = c_str_lit("CustomIfdPair");
        let fi_ifd = make_field_info(65420, 2, 2, TiffDataType::Ifd, 65, 0, &ifd_nm);
        let und_nm = c_str_lit("CustomUndefVar");
        let fi_und = make_field_info(65421, -1, -1, TiffDataType::Undefined, 65, 1, &und_nm);
        let rat_nm = c_str_lit("ZeroDenRat");
        let fi_rat = make_field_info(65422, 1, 1, TiffDataType::Rational, 65, 0, &rat_nm);
        let srat_nm = c_str_lit("ZeroDenSRat");
        let fi_srat = make_field_info(65423, 1, 1, TiffDataType::Srational, 65, 0, &srat_nm);
        assert_eq!(TIFFMergeFieldInfo(te, &fi_ifd, 1), 0);
        assert_eq!(TIFFMergeFieldInfo(te, &fi_und, 1), 0);
        assert_eq!(TIFFMergeFieldInfo(te, &fi_rat, 1), 0);
        assert_eq!(TIFFMergeFieldInfo(te, &fi_srat, 1), 0);

        let ifd_pair = [16_u64, 32_u64];
        assert_eq!(TIFFSetField(te, 65420, ifd_pair.as_ptr()), 1);
        let mut got_ifd_ptr = null::<u64>();
        assert_eq!(TIFFGetField(te, 65420, &mut got_ifd_ptr), 1);
        assert_eq!(std::slice::from_raw_parts(got_ifd_ptr, 2), &ifd_pair);
        // `TagValue::Ifd` coerced to `LRS_ELEM_U32`/`LRS_ELEM_U64` + `c_array_to_tag_value` `Ifd`.
        let ifd_desc = (*te).pipe.borrow().as_ref().unwrap().doc().find_field(65420, TiffDataType::Notype).cloned().unwrap();
        let ifd_u32 = [16_u32, 32_u32];
        assert!(matches!(c_array_to_tag_value(&ifd_desc, LRS_ELEM_U32, 2, ifd_u32.as_ptr().cast()), Ok(tiff_io::tag_value::TagValue::Ifd(_))));
        if let Ok(mut arena) = (*te).dir_arena.try_borrow_mut() {
            let tv_ifd = tiff_io::tag_value::TagValue::Ifd(vec![64, 128]);
            assert!(tag_value_into_arena(&mut arena, 65420, &tv_ifd, LRS_ELEM_U32).is_some());
            assert!(tag_value_into_arena(&mut arena, 65420, &tv_ifd, LRS_ELEM_U64).is_some());
            assert!(tag_value_into_arena(&mut arena, 65421, &tiff_io::tag_value::TagValue::Undefined(b"abc".to_vec()), LRS_ELEM_ASCII).is_some());
            assert!(tag_value_into_arena(&mut arena, 65421, &tiff_io::tag_value::TagValue::Ascii(b"abc\0".to_vec()), LRS_ELEM_U8).is_some());
            for (elem, empty_tv) in [
                (LRS_ELEM_U8, tiff_io::tag_value::TagValue::Byte(vec![])),
                (LRS_ELEM_I8, tiff_io::tag_value::TagValue::SByte(vec![])),
                (LRS_ELEM_U16, tiff_io::tag_value::TagValue::Short(vec![])),
                (LRS_ELEM_I16, tiff_io::tag_value::TagValue::SShort(vec![])),
                (LRS_ELEM_U32, tiff_io::tag_value::TagValue::Long(vec![])),
                (LRS_ELEM_I32, tiff_io::tag_value::TagValue::SLong(vec![])),
                (LRS_ELEM_U64, tiff_io::tag_value::TagValue::Long8(vec![])),
                (LRS_ELEM_I64, tiff_io::tag_value::TagValue::SLong8(vec![])),
                (LRS_ELEM_FLOAT, tiff_io::tag_value::TagValue::Float(vec![])),
                (LRS_ELEM_DOUBLE, tiff_io::tag_value::TagValue::Double(vec![])),
            ] {
                let res = tag_value_into_arena(&mut arena, 65421, &empty_tv, elem);
                assert_eq!(res, Some((0, null())));
            }
        }
        assert!(tag_value_to_u64s(&tiff_io::tag_value::TagValue::Ifd(vec![9])).is_some());
        assert_eq!(extract_first_u64(&tiff_io::tag_value::TagValue::Byte(vec![7])), Some(7));

        let raw_undef = [b'x', b'y'];
        assert_eq!(TIFFSetField(te, 65421, 2_i32, raw_undef.as_ptr()), 1);
        let (mut uc, mut up) = (0_u16, null::<u8>());
        assert_eq!(TIFFGetField(te, 65421, &mut uc, &mut up), 1);
        assert_eq!((uc, *up, *up.add(1)), (2, b'x', b'y'));

        {
            let mut p = (*te).pipe.borrow_mut();
            let pipe = p.as_mut().unwrap();
            pipe.set_field(65422, tiff_io::tag_value::TagValue::Rational(vec![(5, 0)]))
                .unwrap();
            pipe.set_field(65423, tiff_io::tag_value::TagValue::SRational(vec![(-5, 0)]))
                .unwrap();
        }
        let (mut rval, mut srval) = (9.0_f32, 9.0_f32);
        assert_eq!(TIFFGetField(te, 65422, &mut rval), 1);
        assert_eq!(TIFFGetField(te, 65423, &mut srval), 1);
        assert_eq!((rval, srval), (0.0, 0.0));

        assert_eq!(TIFFSetField(te, TIFFTAG_BITSPERSAMPLE, 8_i32), 1);
        assert_eq!(TIFFSetField(te, TIFFTAG_SAMPLESPERPIXEL, 3_i32), 1);
        assert_eq!(TIFFSetField(te, TIFFTAG_SOFTWARE, c_str_lit("abc").as_ptr()), 1);
        let cmap = [0_u16; 256];
        assert_eq!(TIFFSetField(te, TIFFTAG_COLORMAP, cmap.as_ptr(), cmap.as_ptr(), cmap.as_ptr()), 1);
        let tf = [0_u16; 256];
        assert_eq!(TIFFSetField(te, TIFFTAG_TRANSFERFUNCTION, tf.as_ptr(), tf.as_ptr(), tf.as_ptr()), 1);
        assert_eq!(TIFFSetField(te, TIFFTAG_PERSAMPLE, 1_i32), 1);
        let sm = [1.0_f64, 2.0, 3.0];
        assert_eq!(TIFFSetField(te, TIFFTAG_SMINSAMPLEVALUE, sm.as_ptr()), 1);
        let inks = [b'a', 0_u8, b'b', 0_u8];
        assert_eq!(TIFFSetField(te, TIFFTAG_INKNAMES, 4_i32, inks.as_ptr()), 1);

        let (mut pout, mut plen) = (null_mut::<c_char>(), 0_usize);
        assert_eq!(libtiff_rs_format_printdir(te, 0, &mut pout, &mut plen), 1);
        assert!(!pout.is_null() && plen > 0);
        libtiff_rs_free_printdir_buf(pout, plen);

        // `field_cache` contention + `dir_arena` contention while calling `TIFFGetField`.
        {
            let _fc = (*te).field_cache.borrow_mut();
            assert!(TIFFFieldWithTag(te, TIFFTAG_IMAGEWIDTH).is_null());
        }
        {
            let _arena_held = (*te).dir_arena.borrow_mut();
            let mut s: *const c_char = null();
            assert_eq!(TIFFGetField(te, TIFFTAG_SOFTWARE, &mut s), 0);
            let (mut c0, mut c1, mut c2) = (null::<u16>(), null::<u16>(), null::<u16>());
            assert_eq!(TIFFGetField(te, TIFFTAG_COLORMAP, &mut c0, &mut c1, &mut c2), 0);
            assert_eq!(TIFFGetField(te, TIFFTAG_TRANSFERFUNCTION, &mut c0, &mut c1, &mut c2), 0);
            let mut smp = null::<f64>();
            assert_eq!(TIFFGetField(te, TIFFTAG_SMINSAMPLEVALUE, &mut smp), 0);
            assert_eq!(TIFFGetField(te, 65420, &mut got_ifd_ptr), 0);
        }
        // Hold `pipe` mutable borrow while calling `TIFFGetField` on active handle.
        {
            let _held_p = (*te).pipe.borrow_mut();
            let mut w = 0_u32;
            assert_eq!(TIFFGetField(te, TIFFTAG_IMAGEWIDTH, &mut w), 0);
        }
        // Short `TransferFunction` array (< 2^bps) rejected safely in `populate_get_res`.
        (*te)
            .pipe
            .borrow_mut()
            .as_mut()
            .unwrap()
            .set_field(TIFFTAG_TRANSFERFUNCTION, tiff_io::tag_value::TagValue::Short(vec![1, 2]))
            .unwrap();
        let (mut s0, mut s1, mut s2) = (null::<u16>(), null::<u16>(), null::<u16>());
        assert_eq!(TIFFGetField(te, TIFFTAG_TRANSFERFUNCTION, &mut s0, &mut s1, &mut s2), 0);
        // `BitsPerSample = 0` triggers `table_len` `flatten()?` and `classify_descriptor` `Err` in `exec_get_field`.
        assert_eq!(TIFFSetField(te, TIFFTAG_BITSPERSAMPLE, 0_i32), 1);
        assert_eq!(TIFFGetField(te, TIFFTAG_TRANSFERFUNCTION, &mut s0, &mut s1, &mut s2), 0);
        let mut out_exec = LibtiffRsArgValue::default();
        (*te)
            .pipe
            .borrow_mut()
            .as_mut()
            .unwrap()
            .set_field(TIFFTAG_COLORMAP, tiff_io::tag_value::TagValue::Short(vec![1]))
            .unwrap();
        assert_eq!(libtiff_rs_exec_get_field(te, TIFFTAG_COLORMAP, 0, &mut out_exec), 0);

        // Unconfigured pseudo-tag branches in `exec_get_field`, missing descriptor on deferred tag,
        // `build_u64_tag_value` overflows, `field_cache`/`dir_arena` contention, and null `tag_guard_outcome`.
        assert_eq!(TIFFSetField(te, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_NONE)), 1);
        assert_eq!(libtiff_rs_exec_get_field(te, TIFFTAG_SGILOGDATAFMT, 0, &mut out_exec), 0);
        assert_eq!(libtiff_rs_exec_get_field(te, TIFFTAG_PIXARLOGDATAFMT, 0, &mut out_exec), 0);
        assert_eq!(libtiff_rs_exec_get_field(te, TIFFTAG_FAXFILLFUNC, 0, &mut out_exec), 0);
        (*te)
            .dir_arena
            .borrow_mut()
            .deferred_pseudo_tags
            .insert(999_998, tiff_io::tag_value::TagValue::Short(vec![]));
        assert_eq!(libtiff_rs_exec_get_field(te, 999_998, 0, &mut out_exec), 0);

        let u64_over_s = LibtiffRsArgValue {
            kind: LRS_ARG_U64,
            u64_val: 70_000,
            ..Default::default()
        };
        assert_eq!(libtiff_rs_exec_set_field(te, TIFFTAG_SAMPLEFORMAT, &u64_over_s), 0);
        let u64_over_l = LibtiffRsArgValue {
            kind: LRS_ARG_U64,
            u64_val: u64::MAX,
            ..Default::default()
        };
        assert_eq!(libtiff_rs_exec_set_field(te, TIFFTAG_IMAGEWIDTH, &u64_over_l), 0);

        assert_eq!(TIFFSetField(te, TIFFTAG_COMPRESSION, c_int::from(COMPRESSION_ZSTD)), 1);
        {
            let _arena_lock = (*te).dir_arena.borrow_mut();
            assert_eq!(TIFFSetField(te, TIFFTAG_ZSTD_LEVEL, 99_i32), 1);
        }
        {
            let _fc_lock = (*te).field_cache.borrow_mut();
            let nm_fc = c_str_lit("FcContend");
            let fi_fc = make_field_info(65424, 1, 1, TiffDataType::Long, 65, 0, &nm_fc);
            assert_eq!(TIFFMergeFieldInfo(te, &fi_fc, 1), 0);
        }
        {
            let _pipe_lock = (*te).pipe.borrow_mut();
            assert_eq!(libtiff_rs_exec_get_field(te, TIFFTAG_IMAGEWIDTH, 0, &mut out_exec), 0);
            let _ = dir_bps_spp_extra(&*te);
        }
        assert_eq!(extract_first_u64(&tiff_io::tag_value::TagValue::Undefined(vec![5])), Some(5));
        assert_eq!(extract_first_u64(&tiff_io::tag_value::TagValue::Ifd(vec![9])), Some(9));
        assert_eq!(extract_first_u64(&tiff_io::tag_value::TagValue::Short(vec![])), None);
        assert_eq!(TIFFUnsetField(null_mut(), 256), 0);
        assert_eq!(libtiff_rs_plan_set_field(null_mut(), 256, null_mut()), 0);
        assert_eq!(libtiff_rs_exec_set_field(null_mut(), 256, null()), 0);
        assert_eq!(libtiff_rs_exec_get_field(null_mut(), 256, 0, null_mut()), 0);
        libtiff_rs_free_printdir_buf(c"x".as_ptr().cast_mut(), 0);
        let _closed_te = (*te).pipe.borrow_mut().take();
        let _ = dir_bps_spp_extra(&*te);
    }

    // 4. Tiled image strile cache & prechecks (`TILEOFFSETS` / `TILEBYTECOUNTS`), plus re-entrant & truncated strile errors.
    let tile_bytes = build_written_tiff(true, false, 1);
    let h_tile = HandleBox::open_mem(tile_bytes, "r");
    let tt = h_tile.as_ptr();
    // SAFETY: `tt` is valid live tiled TIFF handle.
    unsafe {
        assert_eq!(libtiff_rs_vget_field_precheck(tt, TIFFTAG_TILEOFFSETS), 1);
        assert_eq!(libtiff_rs_vget_field_precheck(tt, TIFFTAG_TILEBYTECOUNTS), 1);
        let (mut toffs, mut tbcs, mut soffs) = (null::<u64>(), null::<u64>(), null::<u64>());
        let mut r_def = LibtiffRsArgValue::default();
        assert_eq!(libtiff_rs_exec_get_field(tt, TIFFTAG_TILEOFFSETS, 1, &mut r_def), 0);
        assert_eq!(TIFFGetField(tt, TIFFTAG_TILEOFFSETS, &mut toffs), 1);
        assert_eq!(TIFFGetField(tt, TIFFTAG_TILEBYTECOUNTS, &mut tbcs), 1);
        assert!(!toffs.is_null() && !tbcs.is_null());
        assert_eq!(TIFFGetField(tt, TIFFTAG_STRIPOFFSETS, &mut soffs), 0);
        // Repeat with `dir_arena` locked when loading fresh tiled strile fails cleanly.
        (*tt).invalidate_strile_caches();
        {
            let _arena_held = (*tt).dir_arena.borrow_mut();
            assert_eq!(TIFFGetField(tt, TIFFTAG_TILEOFFSETS, &mut toffs), 0);
        }
        // Hold `pipe` lock on `tt` so `load_strile_vec` returns reentrant error cleanly.
        {
            let _pipe_held = (*tt).pipe.borrow_mut();
            assert_eq!(TIFFGetField(tt, TIFFTAG_TILEOFFSETS, &mut toffs), 0);
        }
    }

    // Minimal ClassicTIFF with `StripOffsets` count=0 (empty) and count=2 past-EOF (truncated) to cover `load_strile_vec` edges.
    let build_raw_ifd = |strip_cnt: u32, strip_val: u32| -> Vec<u8> {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"II*\0");
        raw.extend_from_slice(&8_u32.to_le_bytes());
        raw.extend_from_slice(&4_u16.to_le_bytes()); // 4 entries
        // 256 ImageWidth = 8
        raw.extend_from_slice(&256_u16.to_le_bytes());
        raw.extend_from_slice(&4_u16.to_le_bytes());
        raw.extend_from_slice(&1_u32.to_le_bytes());
        raw.extend_from_slice(&8_u32.to_le_bytes());
        // 257 ImageLength = 8
        raw.extend_from_slice(&257_u16.to_le_bytes());
        raw.extend_from_slice(&4_u16.to_le_bytes());
        raw.extend_from_slice(&1_u32.to_le_bytes());
        raw.extend_from_slice(&8_u32.to_le_bytes());
        // 273 StripOffsets (LONG, strip_cnt, strip_val)
        raw.extend_from_slice(&273_u16.to_le_bytes());
        raw.extend_from_slice(&4_u16.to_le_bytes());
        raw.extend_from_slice(&strip_cnt.to_le_bytes());
        raw.extend_from_slice(&strip_val.to_le_bytes());
        // 279 StripByteCounts (LONG, strip_cnt, strip_val)
        raw.extend_from_slice(&279_u16.to_le_bytes());
        raw.extend_from_slice(&4_u16.to_le_bytes());
        raw.extend_from_slice(&strip_cnt.to_le_bytes());
        raw.extend_from_slice(&strip_val.to_le_bytes());
        raw.extend_from_slice(&0_u32.to_le_bytes());
        raw
    };
    let h_zero_str = HandleBox::open_mem(build_raw_ifd(0, 0), "rD");
    // SAFETY: `h_zero_str` is live.
    unsafe {
        let mut p_z = null::<u64>();
        let _ = TIFFGetField(h_zero_str.as_ptr(), TIFFTAG_STRIPOFFSETS, &mut p_z);
    }
    let h_trunc_str = HandleBox::open_mem(build_raw_ifd(2, 999_999), "rD");
    // SAFETY: `h_trunc_str` is live; reading past EOF covers `get_strile_*_with_err(0)?` error paths.
    unsafe {
        let mut p_t = null::<u64>();
        assert_eq!(TIFFGetField(h_trunc_str.as_ptr(), TIFFTAG_STRIPOFFSETS, &mut p_t), 0);
        assert_eq!(TIFFGetField(h_trunc_str.as_ptr(), TIFFTAG_STRIPBYTECOUNTS, &mut p_t), 0);

        // Direct internal edge checks (`c_array_to_tag_value` overflows, `load_strile_vec` closed/mismatch,
        // `read_tag_value` closed/arena contention, `populate_get_res` empty scalar, `lookup_descriptor_by_name`).
        let dummy_desc = FieldDescriptor {
            tag: 65430,
            read_count: FieldCount::Variable16,
            write_count: FieldCount::Variable16,
            field_type: TiffDataType::Float,
            field_bit: 65,
            ok_to_change: true,
            pass_count: true,
            name: std::borrow::Cow::Borrowed("OvTest"),
            set_get_type: tiff_io::field::SetGetFieldType::C16Float,
            is_anonymous: false,
            sub_fields: None,
        };
        let dummy_byte = 0_u8;
        assert!(c_array_to_tag_value(&dummy_desc, LRS_ELEM_ASCII, usize::MAX, (&raw const dummy_byte).cast()).is_err());
        assert!(c_array_to_tag_value(&dummy_desc, LRS_ELEM_FLOAT, usize::MAX, (&raw const dummy_byte).cast()).is_err());
        assert!(c_array_to_tag_value(&dummy_desc, LRS_ELEM_DOUBLE, usize::MAX, (&raw const dummy_byte).cast()).is_err());

        assert!(tag_value_to_u64s(&tiff_io::tag_value::TagValue::Long8(vec![8])).is_some());
        assert!(tag_value_to_u64s(&tiff_io::tag_value::TagValue::Short(vec![8])).is_some());
        assert!(tag_value_to_u64s(&tiff_io::tag_value::TagValue::Ascii(vec![0])).is_none());
        assert_eq!(extract_first_u64(&tiff_io::tag_value::TagValue::Long(vec![5])), Some(5));
        assert!(load_strile_vec(&*tt, TIFFTAG_STRIPOFFSETS).unwrap().is_none());
        {
            let _held_tt = (*tt).pipe.borrow_mut();
            assert!(TIFFFieldWithName(tt, c"ImageWidth".as_ptr()).is_null());
            assert!(TIFFFieldWithTag(tt, TIFFTAG_IMAGEWIDTH).is_null());
            let m0 = LibtiffRsArgValue {
                kind: LRS_ARG_MATTEING,
                u64_val: 0,
                ..Default::default()
            };
            assert_eq!(libtiff_rs_exec_set_field(tt, TIFFTAG_MATTEING, &m0), 1);
            let a0 = LibtiffRsArgValue {
                kind: LRS_ARG_ASCII,
                p0: null(),
                ..Default::default()
            };
            assert_eq!(libtiff_rs_exec_set_field(tt, TIFFTAG_SOFTWARE, &a0), 1);
        }
        {
            let _a_tt = (*tt).dir_arena.borrow_mut();
            assert_eq!(TIFFSetField(tt, TIFFTAG_COMPRESSION, c_int::from(tiff_core::tags::COMPRESSION_LZW)), 1);
        }
        let mut plan_s = LibtiffRsFieldPlan {
            kind: LRS_ARG_U16,
            expected_count: 1,
            elem_kind: LRS_ELEM_U16,
        };
        assert!(populate_get_res(&*tt, TIFFTAG_SAMPLEFORMAT, false, plan_s, tiff_io::tag_value::TagValue::Short(vec![])).is_none());
        plan_s.kind = LRS_ARG_I32;
        assert!(populate_get_res(&*tt, TIFFTAG_BADFAXLINES, false, plan_s, tiff_io::tag_value::TagValue::SLong(vec![])).is_none());
        plan_s.kind = LRS_ARG_FLOAT;
        assert!(populate_get_res(&*tt, TIFFTAG_XPOSITION, false, plan_s, tiff_io::tag_value::TagValue::Float(vec![])).is_none());
        plan_s.kind = LRS_ARG_U16_PAIR;
        assert!(populate_get_res(&*tt, TIFFTAG_PAGENUMBER, false, plan_s, tiff_io::tag_value::TagValue::Short(vec![1])).is_none());
        assert!(populate_get_res(&*tt, TIFFTAG_PAGENUMBER, false, plan_s, tiff_io::tag_value::TagValue::Byte(vec![1, 2])).is_some());
        plan_s.kind = LRS_ARG_COLORMAP;
        assert!(populate_get_res(&*tt, TIFFTAG_COLORMAP, false, plan_s, tiff_io::tag_value::TagValue::Short(vec![1, 2])).is_none());
        plan_s.kind = LRS_ARG_ASCII;
        assert!(populate_get_res(&*tt, TIFFTAG_SOFTWARE, false, plan_s, tiff_io::tag_value::TagValue::Byte(vec![])).is_none());
        let _closed_tt = (*tt).pipe.borrow_mut().take();
        assert!(load_strile_vec(&*tt, TIFFTAG_STRIPOFFSETS).is_err());
        assert!(read_tag_value(&*tt, TIFFTAG_IMAGEWIDTH, false).is_none());
        {
            let _a = (*tt).dir_arena.borrow_mut();
            assert!(read_tag_value(&*tt, TIFFTAG_IMAGEWIDTH, false).is_none());
        }
        // `populate_get_res` TransferFunction when `BitsPerSample == 0` -> `flatten()?` None.
        let h_tf0 = HandleBox::open_write("w");
        assert_eq!(TIFFSetField(h_tf0.as_ptr(), TIFFTAG_BITSPERSAMPLE, 0_i32), 1);
        let tf_plan = LibtiffRsFieldPlan {
            kind: LRS_ARG_TRANSFERFUNC,
            expected_count: 256,
            elem_kind: 1,
        };
        assert!(populate_get_res(
            &*h_tf0.as_ptr(),
            TIFFTAG_TRANSFERFUNCTION,
            false,
            tf_plan,
            tiff_io::tag_value::TagValue::Short(vec![1; 256]),
        )
        .is_none());
    }

    // Half-truncated 2-strip ClassicTIFF (`get_strile_*_with_err(0)` Ok, index 1 fails EOF in loop).
    let mut half_trunc = Vec::new();
    half_trunc.extend_from_slice(b"II*\0");
    half_trunc.extend_from_slice(&8_u32.to_le_bytes());
    half_trunc.extend_from_slice(&4_u16.to_le_bytes());
    half_trunc.extend_from_slice(&256_u16.to_le_bytes());
    half_trunc.extend_from_slice(&4_u16.to_le_bytes());
    half_trunc.extend_from_slice(&1_u32.to_le_bytes());
    half_trunc.extend_from_slice(&8_u32.to_le_bytes());
    half_trunc.extend_from_slice(&257_u16.to_le_bytes());
    half_trunc.extend_from_slice(&4_u16.to_le_bytes());
    half_trunc.extend_from_slice(&1_u32.to_le_bytes());
    half_trunc.extend_from_slice(&8_u32.to_le_bytes());
    // Tag 273 count=2 at offset 62 (only 4 bytes available at 62..66!)
    half_trunc.extend_from_slice(&273_u16.to_le_bytes());
    half_trunc.extend_from_slice(&4_u16.to_le_bytes());
    half_trunc.extend_from_slice(&2_u32.to_le_bytes());
    half_trunc.extend_from_slice(&62_u32.to_le_bytes());
    // Tag 279 count=2 at offset 62
    half_trunc.extend_from_slice(&279_u16.to_le_bytes());
    half_trunc.extend_from_slice(&4_u16.to_le_bytes());
    half_trunc.extend_from_slice(&2_u32.to_le_bytes());
    half_trunc.extend_from_slice(&62_u32.to_le_bytes());
    half_trunc.extend_from_slice(&0_u32.to_le_bytes());
    half_trunc.extend_from_slice(&100_u32.to_le_bytes()); // offset 62..66 (missing 2nd u32!)
    let h_half = HandleBox::open_mem(half_trunc, "rD");
    // SAFETY: `h_half` is live.
    unsafe {
        let mut p_h = null::<u64>();
        assert_eq!(TIFFGetField(h_half.as_ptr(), TIFFTAG_STRIPOFFSETS, &mut p_h), 0);
        assert_eq!(TIFFGetField(h_half.as_ptr(), TIFFTAG_STRIPBYTECOUNTS, &mut p_h), 0);
    }

    // BigTIFF raw IFD with `StripOffsets` count > u32::MAX (`load_strile_vec` overflow closure).
    let mut big_ov = Vec::new();
    big_ov.extend_from_slice(b"II+\0");
    big_ov.extend_from_slice(&8_u16.to_le_bytes());
    big_ov.extend_from_slice(&0_u16.to_le_bytes());
    big_ov.extend_from_slice(&16_u64.to_le_bytes());
    big_ov.extend_from_slice(&3_u64.to_le_bytes()); // 3 entries at offset 16 (3*20 + 8 = 68)
    // 256 ImageWidth = 8
    big_ov.extend_from_slice(&256_u16.to_le_bytes());
    big_ov.extend_from_slice(&4_u16.to_le_bytes());
    big_ov.extend_from_slice(&1_u64.to_le_bytes());
    big_ov.extend_from_slice(&8_u64.to_le_bytes());
    // 257 ImageLength = 8
    big_ov.extend_from_slice(&257_u16.to_le_bytes());
    big_ov.extend_from_slice(&4_u16.to_le_bytes());
    big_ov.extend_from_slice(&1_u64.to_le_bytes());
    big_ov.extend_from_slice(&8_u64.to_le_bytes());
    // 273 StripOffsets count = 0x1_0000_0000
    big_ov.extend_from_slice(&273_u16.to_le_bytes());
    big_ov.extend_from_slice(&16_u16.to_le_bytes());
    big_ov.extend_from_slice(&0x1_0000_0000_u64.to_le_bytes());
    big_ov.extend_from_slice(&128_u64.to_le_bytes());
    big_ov.extend_from_slice(&0_u64.to_le_bytes());
    let h_big_ov = HandleBox::open_mem(big_ov, "rD");
    // SAFETY: `h_big_ov` is live.
    unsafe {
        let mut p_bo = null::<u64>();
        assert_eq!(TIFFGetField(h_big_ov.as_ptr(), TIFFTAG_STRIPOFFSETS, &mut p_bo), 0);
    }

    assert!(tag_value_to_u64s(&tiff_io::tag_value::TagValue::Ifd8(vec![8])).is_some());
    assert!(checked_c_byte_len(usize::MAX, 2, "TestOv").is_err());
    assert_eq!(setget_sizes(-1), (0, 0));

    let h_w8 = HandleBox::open_write("w8");
    let w8 = h_w8.as_ptr();
    // SAFETY: `w8` is live writable BigTIFF handle.
    unsafe {
        let nm_b8 = c_str_lit("BigLong8Tag");
        let fi_b8 = make_field_info(65426, 1, 1, TiffDataType::Long8, 65, 0, &nm_b8);
        assert_eq!(TIFFMergeFieldInfo(w8, &fi_b8, 1), 0);
        assert_eq!(TIFFSetField(w8, 65426, u64::MAX), 1);
    }
}

#[test]
fn test_anonymous_builtin_codec_tags_never_dispatch_as_c32_arrays() {
    // ClassicTIFF LE IFD with Compression=1 (NONE) plus anonymous codec tags 317 (Predictor),
    // 292 (Group3Options), and 347 (JPEGTables), plus an unused core tag in EXIF directory.
    let mut raw = Vec::new();
    raw.extend_from_slice(b"II*\0");
    raw.extend_from_slice(&8_u32.to_le_bytes());
    let push_entry = |buf: &mut Vec<u8>, tag: u16, ty: u16, cnt: u32, val: u32| {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&ty.to_le_bytes());
        buf.extend_from_slice(&cnt.to_le_bytes());
        buf.extend_from_slice(&val.to_le_bytes());
    };
    raw.extend_from_slice(&9_u16.to_le_bytes());
    let data_base = 8_u32 + 2 + 9 * 12 + 4;
    let strip_off = data_base;
    let jtables_off = data_base + 8;
    let exif_off = jtables_off + 4;
    push_entry(&mut raw, 256, 4, 1, 8); // ImageWidth
    push_entry(&mut raw, 257, 4, 1, 8); // ImageLength
    push_entry(&mut raw, 259, 3, 1, 1); // Compression = NONE
    push_entry(&mut raw, 273, 4, 1, strip_off); // StripOffsets
    push_entry(&mut raw, 279, 4, 1, 8); // StripByteCounts
    push_entry(&mut raw, 292, 4, 1, 1); // Group3Options (anonymous under NONE)
    push_entry(&mut raw, 317, 3, 1, 2); // Predictor (anonymous under NONE)
    push_entry(&mut raw, 347, 7, 4, jtables_off); // JPEGTables (anonymous under NONE)
    push_entry(&mut raw, 34665, 13, 1, exif_off); // ExifIFD
    raw.extend_from_slice(&0_u32.to_le_bytes());
    raw.extend_from_slice(&[0_u8; 8]); // dummy strip bytes
    raw.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xD9]);
    // Minimal EXIF IFD containing core tag 256 (ImageWidth = 8) anonymously.
    raw.extend_from_slice(&1_u16.to_le_bytes());
    push_entry(&mut raw, 256, 4, 1, 8);
    raw.extend_from_slice(&0_u32.to_le_bytes());

    let h = HandleBox::open_mem(raw, "r");
    let tif = h.as_ptr();
    // SAFETY: `tif` is a live open handle with single-arg stack buffers matching C callers.
    unsafe {
        let mut pred_get = 0x5A5A_u16;
        assert_eq!(libtiff_rs_vget_field_precheck(tif, TIFFTAG_PREDICTOR), 0);
        assert_eq!(TIFFGetField(tif, TIFFTAG_PREDICTOR, &mut pred_get), 0);
        assert_eq!(pred_get, 0x5A5A);

        let mut direct_res = LibtiffRsArgValue::default();
        assert_eq!(libtiff_rs_exec_get_field(tif, TIFFTAG_PREDICTOR, 0, &mut direct_res), 0);

        let mut pred_def = 0x5A5A_u16;
        assert_eq!(TIFFGetFieldDefaulted(tif, TIFFTAG_PREDICTOR, &mut pred_def), 0);
        assert_eq!(pred_def, 0);

        let mut g3 = 0xDEAD_BEEF_u32;
        assert_eq!(
            TIFFGetField(tif, tiff_core::tags::TIFFTAG_GROUP3OPTIONS, &mut g3),
            0
        );
        assert_eq!(g3, 0xDEAD_BEEF);

        let mut jt_cnt = 123_u32;
        let mut jt_ptr = null::<u8>();
        assert_eq!(TIFFGetField(tif, TIFFTAG_JPEGTABLES, &mut jt_cnt, &mut jt_ptr), 0);
        assert_eq!(jt_cnt, 123);
        assert!(jt_ptr.is_null());

        assert_eq!(TIFFSetField(tif, TIFFTAG_PREDICTOR, 2_i32), 0);
        let mut plan = LibtiffRsFieldPlan::default();
        assert_eq!(libtiff_rs_plan_set_field(tif, TIFFTAG_PREDICTOR, &mut plan), 0);

        // Non-active codec tags are dropped at IFD read (never registered anonymously); only ExifIFD
        // (FIELD_CUSTOM) stays in the tag list when present.
        assert_eq!(TIFFGetTagListCount(tif), 1);
        assert_eq!(TIFFGetTagListEntry(tif, 0), tiff_core::tags::TIFFTAG_EXIFIFD);
        assert!(TIFFFindField(tif, TIFFTAG_PREDICTOR, 0).is_null());
        assert!(TIFFFieldWithTag(tif, TIFFTAG_PREDICTOR).is_null());
        assert!(lookup_descriptor(&*tif, tif, TIFFTAG_PREDICTOR, TiffDataType::Notype).is_none());

        // Synthetic unconfigured anonymous codec descriptor is also rejected by `is_unconfigured_anon_codec`.
        let mut tmp_reg = tiff_io::FieldRegistry::empty();
        let mut synth_anon = tmp_reg
            .register_anonymous(TIFFTAG_PREDICTOR, TiffDataType::Short)
            .clone();
        assert!(synth_anon.is_anonymous);
        assert!(is_unconfigured_anon_codec(TIFFTAG_PREDICTOR, &synth_anon));
        synth_anon.is_anonymous = false;
        assert!(!is_unconfigured_anon_codec(TIFFTAG_PREDICTOR, &synth_anon));

        // EXIF directory with core tag 256 uses upstream C32 anonymous dispatch.
        assert_eq!(crate::dir_ffi::TIFFReadEXIFDirectory(tif, u64::from(exif_off)), 1);
        assert_eq!(TIFFGetTagListCount(tif), 1);
        assert_eq!(TIFFGetTagListEntry(tif, 0), TIFFTAG_IMAGEWIDTH);
        let mut exif_cnt = 0_u32;
        let mut exif_ptr = null::<u32>();
        assert_eq!(TIFFGetField(tif, TIFFTAG_IMAGEWIDTH, &mut exif_cnt, &mut exif_ptr), 1);
        assert_eq!(exif_cnt, 1);
        assert_eq!(*exif_ptr, 8);
    }

    // Main IFD with ONLY non-active codec tags (no ExifIFD) yields TIFFGetTagListCount == 0.
    let mut raw_no_exif = Vec::new();
    raw_no_exif.extend_from_slice(b"II*\0");
    raw_no_exif.extend_from_slice(&8_u32.to_le_bytes());
    raw_no_exif.extend_from_slice(&8_u16.to_le_bytes());
    let base2 = 8_u32 + 2 + 8 * 12 + 4;
    push_entry(&mut raw_no_exif, 256, 4, 1, 8);
    push_entry(&mut raw_no_exif, 257, 4, 1, 8);
    push_entry(&mut raw_no_exif, 259, 3, 1, 1);
    push_entry(&mut raw_no_exif, 273, 4, 1, base2);
    push_entry(&mut raw_no_exif, 279, 4, 1, 8);
    push_entry(&mut raw_no_exif, 292, 4, 1, 1);
    push_entry(&mut raw_no_exif, 317, 3, 1, 2);
    push_entry(&mut raw_no_exif, 347, 7, 4, base2 + 8);
    raw_no_exif.extend_from_slice(&0_u32.to_le_bytes());
    raw_no_exif.extend_from_slice(&[0_u8; 8]);
    raw_no_exif.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xD9]);
    let h2 = HandleBox::open_mem(raw_no_exif, "r");
    // SAFETY: `h2` is a live open handle.
    unsafe {
        assert_eq!(TIFFGetTagListCount(h2.as_ptr()), 0);
    }
}

#[test]
fn test_wave7c_tag_ffi_coverage() {
    let _diag_guard = crate::DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let h = HandleBox::open_mem(Vec::new(), "w");
    let tif = h.as_ptr();
    // SAFETY: `tif` is a valid live write handle.
    unsafe {
        assert_eq!(TIFFSetField(tif, TIFFTAG_IMAGEWIDTH, 8_u32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_IMAGELENGTH, 4_u32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, 3_u32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_COMPRESSION, u32::from(COMPRESSION_NONE)), 1);

        // MATTEING=1 fails cleanly when SamplesPerPixel is scalar? Wait: set_field accepts ExtraSamples,
        // and Matteing=1 sets ExtraSamples=[1]. Then Matteing=0 unsets ExtraSamples even cleanly when pipe=None.
        assert_eq!(TIFFSetField(tif, TIFFTAG_MATTEING, 1_u32), 1);
        assert!(lookup_descriptor_by_name(&*tif, tif, "Compression").is_some());
        assert!(lookup_descriptor_by_name(&*tif, tif, "NoSuchFieldName").is_none());

        // Exercise pipe == None paths cleanly + MATTEING=0 unset + MATTEING=1 domain failure with spp=1.
        let saved = (*tif).pipe.borrow_mut().take();
        assert_eq!(TIFFUnsetField(tif, TIFFTAG_MATTEING), 0);
        assert_eq!(TIFFSetField(tif, TIFFTAG_MATTEING, 1_u32), 0);
        assert!(load_strile_vec(&*tif, TIFFTAG_STRIPOFFSETS).is_err());
        *(*tif).pipe.borrow_mut() = saved;

        assert_eq!(TIFFSetField(tif, TIFFTAG_MATTEING, 0_u32), 1);
        let mut get_res = LibtiffRsArgValue::default();
        assert_eq!(
            libtiff_rs_exec_get_field(tif, TIFFTAG_MATTEING, 0, &mut get_res),
            0
        );
        assert_eq!(
            libtiff_rs_exec_get_field(tif, TIFFTAG_TILEOFFSETS, 0, &mut get_res),
            0
        );
        {
            let _held = (*tif).pipe.borrow_mut();
            assert!(load_strile_vec(&*tif, TIFFTAG_STRIPOFFSETS).is_err());
        }
        assert_eq!(TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, 1_u32), 1);
        assert_eq!(TIFFSetField(tif, TIFFTAG_MATTEING, 1_u32), 1);

        // EXIF custom directory rejects Compression via TIFFSetField (`lookup_dispatch_descriptor` None).
        let exif_h = HandleBox::open_write("w");
        assert_eq!(crate::dir_ffi::TIFFCreateEXIFDirectory(exif_h.as_ptr()), 0);
        let comp_arg = LibtiffRsArgValue {
            kind: LRS_ARG_U16,
            u64_val: 1,
            ..Default::default()
        };
        assert_eq!(
            libtiff_rs_exec_set_field(exif_h.as_ptr(), TIFFTAG_COMPRESSION, &comp_arg),
            0
        );

        // While writing scanlines, MATTEING=1 hits set_field Error branch cleanly.
        let w_tmp = HandleBox::open_write("w");
        let wt = w_tmp.as_ptr();
        assert_eq!(TIFFSetField(wt, TIFFTAG_IMAGEWIDTH, 4_u32), 1);
        assert_eq!(TIFFSetField(wt, TIFFTAG_IMAGELENGTH, 4_u32), 1);
        assert_eq!(TIFFSetField(wt, TIFFTAG_BITSPERSAMPLE, 8_u32), 1);
        assert_eq!(TIFFSetField(wt, TIFFTAG_SAMPLESPERPIXEL, 2_u32), 1);
        let mut scan_row = [0_u8; 8];
        assert_eq!(
            crate::io_ffi::TIFFWriteScanline(wt, scan_row.as_mut_ptr().cast(), 0, 0),
            1
        );
        assert_eq!(TIFFSetField(wt, TIFFTAG_MATTEING, 1_u32), 0);

        // With active compression == NONE, predictor & JPEG descriptors are absent / unknown.
        assert_eq!(TIFFUnsetField(tif, TIFFTAG_PREDICTOR), 0);
        assert_eq!(TIFFGetField(tif, TIFFTAG_PREDICTOR, &mut 0_u16), 0);
        assert_eq!(TIFFGetFieldDefaulted(tif, TIFFTAG_PREDICTOR, &mut 0_u16), 0);
    }
}
