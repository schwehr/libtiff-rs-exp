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

use std::ffi::{c_char, c_int, c_void, CStr};
use std::mem::MaybeUninit;
use std::ptr::null_mut;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};

use tiff_codecs::{CodecRegistry, TiffPipeline};
use tiff_core::alloc::OpenOptions;
use tiff_core::color::{D50_X0, D50_Y0, D50_Z0, SGILOGENCODE_NODITHER};
use tiff_core::error::TiffResult;
use tiff_core::tags;
use tiff_io::stream::DiagnosticHandler;
use tiff_io::{MemoryIo, TagValue, TiffIo};
use tiff_rgba::{rgba_get_r, rgba_pack};

use crate::color_ffi::{TIFFCIELabToXYZ, TIFFXYZToRGB, TIFFYCbCrtoRGB};
use crate::handle::{
    CapiDiagnosticHandler, ClientProcs, HandleOpenOpts, RgbaGetRoutine, TiffHandle,
    TileContigRoutine, TileSeparateRoutine,
};
use crate::DIAG_HANDLER_TEST_LOCK;

use super::*;

#[derive(Clone)]
struct SharedMemIo(Arc<Mutex<MemoryIo>>);

impl SharedMemIo {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(MemoryIo::new("rgba_test.tif"))))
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
struct DiagCapture {
    errors: Vec<String>,
    warnings: Vec<String>,
}

unsafe extern "C-unwind" fn test_extr_error(
    _tif: *mut TiffHandle,
    ud: *mut c_void,
    module: *const c_char,
    fmt: *const c_char,
    ap: *mut c_void,
) -> c_int {
    unsafe extern "C" {
        fn vsnprintf(s: *mut c_char, n: usize, format: *const c_char, arg: *mut c_void) -> c_int;
    }
    // SAFETY: `ud`, `fmt`, `ap`, and nullable `module` are valid during diagnostic callback.
    unsafe {
        let cap = &mut *(ud as *mut DiagCapture);
        let mut buf = [0_u8; 512];
        let _ = vsnprintf(buf.as_mut_ptr() as *mut c_char, buf.len(), fmt, ap);
        let m = if module.is_null() {
            String::new()
        } else {
            CStr::from_ptr(module).to_string_lossy().into_owned()
        };
        let msg = CStr::from_ptr(buf.as_ptr() as *const c_char)
            .to_string_lossy()
            .into_owned();
        cap.errors.push(format!("{m}: {msg}"));
        1
    }
}

unsafe extern "C-unwind" fn test_extr_warn(
    _tif: *mut TiffHandle,
    ud: *mut c_void,
    module: *const c_char,
    fmt: *const c_char,
    ap: *mut c_void,
) -> c_int {
    unsafe extern "C" {
        fn vsnprintf(s: *mut c_char, n: usize, format: *const c_char, arg: *mut c_void) -> c_int;
    }
    // SAFETY: `ud`, `fmt`, `ap`, and nullable `module` are valid during diagnostic callback.
    unsafe {
        let cap = &mut *(ud as *mut DiagCapture);
        let mut buf = [0_u8; 512];
        let _ = vsnprintf(buf.as_mut_ptr() as *mut c_char, buf.len(), fmt, ap);
        let m = if module.is_null() {
            String::new()
        } else {
            CStr::from_ptr(module).to_string_lossy().into_owned()
        };
        let msg = CStr::from_ptr(buf.as_ptr() as *const c_char)
            .to_string_lossy()
            .into_owned();
        cap.warnings.push(format!("{m}: {msg}"));
        1
    }
}

struct TestHandle {
    ptr: *mut TiffHandle,
    diag: Box<DiagCapture>,
}

impl TestHandle {
    fn open_bytes(bytes: Vec<u8>) -> Self {
        Self::open_bytes_with_opts(bytes, OpenOptions::default())
    }

    fn open_bytes_with_opts(bytes: Vec<u8>, rust_opts: OpenOptions) -> Self {
        let mut diag = Box::new(DiagCapture::default());
        let diag_ptr = &mut *diag as *mut DiagCapture as usize;
        let opts = HandleOpenOpts {
            max_single_mem_alloc: rust_opts.max_single_mem_alloc,
            max_cumulated_mem_alloc: rust_opts.max_cumulated_mem_alloc,
            warn_about_unknown_tags: rust_opts.warn_about_unknown_tags,
            errorhandler: Some(test_extr_error),
            errorhandler_user_data: diag_ptr,
            warnhandler: Some(test_extr_warn),
            warnhandler_user_data: diag_ptr,
        };
        let tif_slot = Arc::new(AtomicUsize::new(0));
        let cd_slot = Arc::new(AtomicUsize::new(0));
        let handler: Arc<dyn DiagnosticHandler> = Arc::new(CapiDiagnosticHandler::new(
            Arc::clone(&tif_slot),
            Arc::clone(&cd_slot),
            opts,
        ));
        let pipe = TiffPipeline::open_with_options(
            Box::new(MemoryIo::read_only(bytes, "mem.tif")),
            "r",
            rust_opts,
            handler,
            CodecRegistry::default_registry().clone(),
        )
        .expect("open test tiff");
        let ptr = Box::into_raw(Box::new(TiffHandle::new(
            "mem.tif",
            0,
            -1,
            cd_slot,
            tif_slot,
            ClientProcs::default(),
            opts,
            Some(pipe),
        )));
        // SAFETY: `ptr` was just allocated with `Box::into_raw`.
        unsafe { (*ptr).bind_self_ptr(ptr) };
        Self { ptr, diag }
    }

    fn empty_closed() -> Self {
        let mut diag = Box::new(DiagCapture::default());
        let diag_ptr = &mut *diag as *mut DiagCapture as usize;
        let opts = HandleOpenOpts {
            errorhandler: Some(test_extr_error),
            errorhandler_user_data: diag_ptr,
            warnhandler: Some(test_extr_warn),
            warnhandler_user_data: diag_ptr,
            ..HandleOpenOpts::default()
        };
        let ptr = Box::into_raw(Box::new(TiffHandle::new(
            "closed.tif",
            0,
            -1,
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
            ClientProcs::default(),
            opts,
            None,
        )));
        // SAFETY: `ptr` was just allocated with `Box::into_raw`.
        unsafe { (*ptr).bind_self_ptr(ptr) };
        Self { ptr, diag }
    }

    fn as_ptr(&self) -> *mut TiffHandle {
        self.ptr
    }

    fn release_handle(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was allocated via `Box::into_raw` and not yet freed.
            unsafe { drop(Box::from_raw(self.ptr)) };
            self.ptr = null_mut();
        }
    }
}

impl Drop for TestHandle {
    fn drop(&mut self) {
        self.release_handle();
    }
}

fn build_tiff<F>(f: F) -> Vec<u8>
where
    F: FnOnce(&mut TiffPipeline),
{
    let mem = SharedMemIo::new();
    {
        let mut pipe = TiffPipeline::create(Box::new(mem.clone()), "wl").unwrap();
        f(&mut pipe);
        pipe.write_directory().unwrap();
        pipe.flush().unwrap();
    }
    mem.to_vec()
}

#[allow(clippy::too_many_arguments)]
fn set_stripped_tags(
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
    p.set_field(
        tags::TIFFTAG_COMPRESSION,
        TagValue::Short(vec![tags::COMPRESSION_NONE]),
    )
    .unwrap();
    p.set_field(tags::TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![rps]))
        .unwrap();
    p.set_field(
        tags::TIFFTAG_ORIENTATION,
        TagValue::Short(vec![tags::ORIENTATION_TOPLEFT]),
    )
    .unwrap();
}

fn c_emsg_str(buf: &[c_char; 1024]) -> String {
    // SAFETY: Test passes NUL-terminated buffer written by `write_emsg`.
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

fn make_rgb_4x3_tiff(orient: u16) -> Vec<u8> {
    build_tiff(|p| {
        set_stripped_tags(
            p,
            4,
            3,
            8,
            3,
            tags::PHOTOMETRIC_RGB,
            tags::PLANARCONFIG_CONTIG,
            2,
        );
        p.set_field(tags::TIFFTAG_ORIENTATION, TagValue::Short(vec![orient]))
            .unwrap();
        let mut s0 = Vec::new();
        for y in 0..2u8 {
            for x in 0..4u8 {
                s0.extend_from_slice(&[10 + x * 10 + y * 50, 20 + x, 30 + y]);
            }
        }
        let mut s1 = Vec::new();
        for x in 0..4u8 {
            s1.extend_from_slice(&[10 + x * 10 + 100, 20 + x, 32]);
        }
        p.write_encoded_strip(0, &s0).unwrap();
        p.write_encoded_strip(1, &s1).unwrap();
    })
}

fn make_corrupt_strip_tiff() -> Vec<u8> {
    build_tiff(|p| {
        set_stripped_tags(
            p,
            4,
            4,
            8,
            3,
            tags::PHOTOMETRIC_RGB,
            tags::PLANARCONFIG_CONTIG,
            2,
        );
        p.set_field(
            tags::TIFFTAG_COMPRESSION,
            TagValue::Short(vec![tags::COMPRESSION_LZW]),
        )
        .unwrap();
        let s0 = vec![0xAAu8; 4 * 2 * 3];
        p.write_encoded_strip(0, &s0).unwrap();
        // Deliberately write corrupt LZW data into strip 1.
        p.write_raw_strip(1, &[0xFF, 0xFF, 0xFF, 0xFF]).unwrap();
    })
}

fn make_corrupt_tile_tiff() -> Vec<u8> {
    build_tiff(|p| {
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8]))
            .unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4]))
            .unwrap();
        p.set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![4]))
            .unwrap();
        p.set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![4]))
            .unwrap();
        p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))
            .unwrap();
        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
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
            TagValue::Short(vec![tags::COMPRESSION_LZW]),
        )
        .unwrap();
        p.write_encoded_tile(0, &[0x42u8; 4 * 4 * 3]).unwrap();
        p.write_raw_tile(1, &[0xFF, 0xFF, 0xFF, 0xFF]).unwrap();
    })
}

#[test]
fn test_rgba_image_ok_and_emsg_truncation() {
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut emsg = [0 as c_char; 1024];

    // SAFETY: Tests null pointer guards, closed handles, and stack `emsg[1024]`.
    unsafe {
        assert_eq!(TIFFRGBAImageOK(null_mut(), emsg.as_mut_ptr()), 0);
        assert!(c_emsg_str(&emsg).contains("NULL"));
        assert_eq!(TIFFRGBAImageOK(null_mut(), null_mut()), 0);

        let closed = TestHandle::empty_closed();
        assert_eq!(TIFFRGBAImageOK(closed.as_ptr(), emsg.as_mut_ptr()), 0);
        assert!(c_emsg_str(&emsg).contains("closed"));

        let ok_bytes = make_rgb_4x3_tiff(tags::ORIENTATION_TOPLEFT);
        let h_ok = TestHandle::open_bytes(ok_bytes);
        assert_eq!(TIFFRGBAImageOK(h_ok.as_ptr(), emsg.as_mut_ptr()), 1);

        // Mutably borrowed pipe fails cleanly.
        {
            let _borrowed = (*h_ok.as_ptr()).pipe.borrow_mut();
            assert_eq!(TIFFRGBAImageOK(h_ok.as_ptr(), emsg.as_mut_ptr()), 0);
            assert!(c_emsg_str(&emsg).contains("borrowed"));
        }

        // Unsupported 24-bit and float TIFFs fail with populated emsg.
        let bad_24 = build_tiff(|p| {
            set_stripped_tags(
                p,
                2,
                2,
                24,
                1,
                tags::PHOTOMETRIC_MINISBLACK,
                tags::PLANARCONFIG_CONTIG,
                2,
            );
            p.write_raw_strip(0, &[0u8; 12]).unwrap();
        });
        let h_bad = TestHandle::open_bytes(bad_24);
        assert_eq!(TIFFRGBAImageOK(h_bad.as_ptr(), emsg.as_mut_ptr()), 0);
        assert!(c_emsg_str(&emsg).contains("24-bit"));

        // Direct test of write_emsg truncation over 1023 bytes + interior NUL + multibyte UTF-8
        // hitting a char boundary mid-character (1022 + 2-byte 'é' crosses 1023).
        let mut long_buf = [0x7F as c_char; 1024];
        let long_msg = format!("A\0{}", "é".repeat(700));
        write_emsg(long_buf.as_mut_ptr(), &long_msg);
        assert_eq!(long_buf[1023], 0);
        let s = c_emsg_str(&long_buf);
        assert!(s.starts_with("Aé"));
        assert!(s.len() <= 1023);

        let odd_utf8 = format!("{}é", "a".repeat(1022));
        write_emsg(long_buf.as_mut_ptr(), &odd_utf8);
        assert_eq!(c_emsg_str(&long_buf).len(), 1022);
        write_emsg(null_mut(), "ignored");

        assert!(RowTableU32::from_flat(&[]).is_none());
        clear_c_img_buffers(null_mut());
        emit_handle_tiff_err(null_mut(), "TestMod", &TiffError::Unsupported("u".into()));
    }
}

#[test]
fn test_begin_populates_all_fields_and_side_tables() {
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut emsg = [0 as c_char; 1024];

    // 1. Bilevel 1-bit MINISWHITE -> BWmap + Map
    let bw1_bytes = build_tiff(|p| {
        set_stripped_tags(
            p,
            8,
            2,
            1,
            1,
            tags::PHOTOMETRIC_MINISWHITE,
            tags::PLANARCONFIG_CONTIG,
            2,
        );
        p.write_encoded_strip(0, &[0xF0, 0x0F]).unwrap();
    });
    let h_bw = TestHandle::open_bytes(bw1_bytes);
    let mut img_uninit = MaybeUninit::<CTiffRgbaImage>::uninit();

    // SAFETY: `img_uninit` filled with 0xAA garbage first to prove `Begin` does not read uninit memory.
    unsafe {
        std::ptr::write_bytes(img_uninit.as_mut_ptr() as *mut u8, 0xAA, size_of::<CTiffRgbaImage>());
        let img = img_uninit.as_mut_ptr();
        assert_eq!(TIFFRGBAImageBegin(img, h_bw.as_ptr(), 1, emsg.as_mut_ptr()), 1);
        let r = &*img;
        assert_eq!(r.tif, h_bw.as_ptr());
        assert_eq!(r.stoponerr, 1);
        assert_eq!(r.is_contig, 1);
        assert_eq!(r.alpha, 0);
        assert_eq!(r.width, 8);
        assert_eq!(r.height, 2);
        assert_eq!(r.bitspersample, 1);
        assert_eq!(r.samplesperpixel, 1);
        assert_eq!(r.orientation, tags::ORIENTATION_TOPLEFT);
        assert_eq!(r.req_orientation, tags::ORIENTATION_BOTLEFT);
        assert_eq!(r.photometric, tags::PHOTOMETRIC_MINISWHITE);
        assert!(r.redcmap.is_null());
        assert!(r.greencmap.is_null());
        assert!(r.bluecmap.is_null());
        assert!(r.get.is_some());
        assert!(r.put.contig.is_some());
        assert!(!r.map.is_null());
        assert!(!r.bwmap.is_null());
        assert!(r.palmap.is_null());
        assert!(r.ycbcr.is_null());
        assert!(r.cielab.is_null());
        assert!(r.ua_to_aa.is_null());
        assert!(r.bitdepth16_to_8.is_null());
        assert_eq!(r.row_offset, 0);
        assert_eq!(r.col_offset, 0);
        // Byte 0x80 (MSB=1 -> MINISWHITE -> black) vs 0x00 (white).
        assert_eq!(*(*r.bwmap.add(0x80)).add(0), rgba_pack(0, 0, 0, 255));
        assert_eq!(*(*r.bwmap.add(0x00)).add(0), rgba_pack(255, 255, 255, 255));
        TIFFRGBAImageEnd(img);
        assert!((*img).bwmap.is_null());
        assert!((*img).map.is_null());
        // Idempotent second End.
        TIFFRGBAImageEnd(img);
        TIFFRGBAImageEnd(null_mut());
    }

    // 2. Palette 4-bit (16-bit colormap + 8-bit legacy warning) -> red/green/bluecmap + PALmap
    let pal_bytes = build_tiff(|p| {
        set_stripped_tags(
            p,
            4,
            2,
            4,
            1,
            tags::PHOTOMETRIC_PALETTE,
            tags::PLANARCONFIG_CONTIG,
            2,
        );
        let mut cmap = vec![0u16; 16 * 3];
        cmap[1] = 0xAB00;
        cmap[16 + 1] = 0xCD00;
        cmap[32 + 1] = 0xEF00;
        p.set_field(tags::TIFFTAG_COLORMAP, TagValue::Short(cmap))
            .unwrap();
        p.write_encoded_strip(0, &[0x10, 0x01, 0x10, 0x01]).unwrap();
    });
    let h_pal = TestHandle::open_bytes(pal_bytes);
    // SAFETY: `img_uninit` was initialized/ended above; re-begun cleanly.
    unsafe {
        let img = img_uninit.as_mut_ptr();
        assert_eq!(TIFFRGBAImageBegin(img, h_pal.as_ptr(), 0, emsg.as_mut_ptr()), 1);
        let r = &*img;
        assert!(!r.redcmap.is_null());
        assert!(!r.greencmap.is_null());
        assert!(!r.bluecmap.is_null());
        assert!(!r.palmap.is_null());
        assert_eq!(*r.redcmap.add(1), 0xAB);
        assert_eq!(*r.greencmap.add(1), 0xCD);
        assert_eq!(*r.bluecmap.add(1), 0xEF);
        assert_eq!(*(*r.palmap.add(0x10)).add(0), rgba_pack(0xAB, 0xCD, 0xEF, 255));
        assert_eq!(*(*r.palmap.add(0x10)).add(1), rgba_pack(0, 0, 0, 255));

        // Double Begin on same `img` without calling `End` cleans up previous entry cleanly!
        let rgba16_bytes = build_tiff(|p| {
            set_stripped_tags(
                p,
                2,
                1,
                16,
                4,
                tags::PHOTOMETRIC_RGB,
                tags::PLANARCONFIG_CONTIG,
                1,
            );
            p.set_field(
                tags::TIFFTAG_EXTRASAMPLES,
                TagValue::Short(vec![tags::EXTRASAMPLE_UNASSALPHA]),
            )
            .unwrap();
            p.write_encoded_strip(0, &[0u8; 2 * 4 * 2]).unwrap();
        });
        let h_rgba16 = TestHandle::open_bytes(rgba16_bytes);
        assert_eq!(TIFFRGBAImageBegin(img, h_rgba16.as_ptr(), 0, emsg.as_mut_ptr()), 1);
        assert_eq!((*img).alpha, c_int::from(tags::EXTRASAMPLE_UNASSALPHA));
        assert!(!(*img).ua_to_aa.is_null());
        assert!(!(*img).bitdepth16_to_8.is_null());
        assert!((*img).palmap.is_null());
        assert!((*img).redcmap.is_null());
        assert_eq!(*(*img).bitdepth16_to_8.add(65535), 255);
        assert_eq!(*(*img).ua_to_aa.add(128 * 256 + 255), 128);
        TIFFRGBAImageEnd(img);
        assert!((*img).ua_to_aa.is_null());
        assert!((*img).bitdepth16_to_8.is_null());
    }

    // 3. YCbCr [2, 2] -> ycbcr table block compatible with TIFFYCbCrtoRGB
    let ycbcr_bytes = build_tiff(|p| {
        set_stripped_tags(
            p,
            2,
            2,
            8,
            3,
            tags::PHOTOMETRIC_YCBCR,
            tags::PLANARCONFIG_CONTIG,
            2,
        );
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2]))
            .unwrap();
        p.write_raw_strip(0, &[200, 200, 200, 200, 128, 128]).unwrap();
    });
    let h_ycbcr = TestHandle::open_bytes(ycbcr_bytes);
    // SAFETY: `img_uninit` holds valid writable `CTiffRgbaImage`.
    unsafe {
        let img = img_uninit.as_mut_ptr();
        assert_eq!(TIFFRGBAImageBegin(img, h_ycbcr.as_ptr(), 0, emsg.as_mut_ptr()), 1);
        assert!(!(*img).ycbcr.is_null());
        let tbl = &*(*img).ycbcr;
        assert_eq!(*tbl.clamptab.offset(-1), 0);
        assert_eq!(*tbl.clamptab.add(123), 123);
        assert_eq!(*tbl.clamptab.add(300), 255);
        let (mut rr, mut gg, mut bb) = (0_u32, 0_u32, 0_u32);
        TIFFYCbCrtoRGB((*img).ycbcr, 200, 128, 128, &mut rr, &mut gg, &mut bb);
        assert!((rr as i32 - 200).abs() <= 1);
        assert!((gg as i32 - 200).abs() <= 1);
        assert!((bb as i32 - 200).abs() <= 1);
        TIFFRGBAImageEnd(img);
        assert!((*img).ycbcr.is_null());
    }

    // 4. CIE L*a*b* -> cielab table block compatible with TIFFCIELabToXYZ / TIFFXYZToRGB
    let lab_bytes = build_tiff(|p| {
        set_stripped_tags(
            p,
            2,
            1,
            8,
            3,
            tags::PHOTOMETRIC_CIELAB,
            tags::PLANARCONFIG_CONTIG,
            1,
        );
        let sum = D50_X0 + D50_Y0 + D50_Z0;
        p.set_field(
            tags::TIFFTAG_WHITEPOINT,
            TagValue::Float(vec![D50_X0 / sum, D50_Y0 / sum]),
        )
        .unwrap();
        p.write_encoded_strip(0, &[255, 0, 0, 128, 0, 0]).unwrap();
    });
    let h_lab = TestHandle::open_bytes(lab_bytes);
    // SAFETY: `img_uninit` holds valid writable `CTiffRgbaImage`.
    unsafe {
        let img = img_uninit.as_mut_ptr();
        assert_eq!(TIFFRGBAImageBegin(img, h_lab.as_ptr(), 0, emsg.as_mut_ptr()), 1);
        assert!(!(*img).cielab.is_null());
        let (mut x, mut y, mut z) = (0.0_f32, 0.0_f32, 0.0_f32);
        TIFFCIELabToXYZ((*img).cielab, 255, 0, 0, &mut x, &mut y, &mut z);
        let (mut rr, mut gg, mut bb) = (0_u32, 0_u32, 0_u32);
        TIFFXYZToRGB((*img).cielab, x, y, z, &mut rr, &mut gg, &mut bb);
        let mut lab_raster = [0u32; 2];
        (*img).req_orientation = tags::ORIENTATION_TOPLEFT;
        assert_eq!(TIFFRGBAImageGet(img, lab_raster.as_mut_ptr(), 2, 1), 1);
        assert_eq!(lab_raster[0], rgba_pack(rr as u8, gg as u8, bb as u8, 255));
        assert!(rr >= 245 && gg >= 245 && bb >= 200);
        TIFFRGBAImageEnd(img);
        assert!((*img).cielab.is_null());
    }

    // 5. SGILog LogLuv restores BitsPerSample=32 & clean dir + tracked LUT memory on End
    let logluv_bytes = build_tiff(|p| {
        set_stripped_tags(
            p,
            2,
            1,
            32,
            3,
            tags::PHOTOMETRIC_LOGLUV,
            tags::PLANARCONFIG_CONTIG,
            1,
        );
        p.set_field(
            tags::TIFFTAG_COMPRESSION,
            TagValue::Short(vec![tags::COMPRESSION_SGILOG]),
        )
        .unwrap();
        p.set_field(
            tags::TIFFTAG_SGILOGDATAFMT,
            TagValue::SLong(vec![tags::SGILOGDATAFMT_FLOAT]),
        )
        .unwrap();
        let floats = [0.25_f32, 0.30, 0.28, 0.40, 0.45, 0.42];
        let mut raw = Vec::with_capacity(floats.len() * 4);
        for f in floats {
            raw.extend_from_slice(&f.to_ne_bytes());
        }
        p.write_encoded_strip(0, &raw).unwrap();
    });
    let h_luv = TestHandle::open_bytes(logluv_bytes);
    // SAFETY: `h_luv` and `img_uninit` are valid.
    unsafe {
        let orig_bps = (*h_luv.as_ptr())
            .pipe
            .borrow()
            .as_ref()
            .unwrap()
            .get_field(tags::TIFFTAG_BITSPERSAMPLE)
            .and_then(|v| v.as_u16());
        assert_eq!(orig_bps, Some(16));

        let img = img_uninit.as_mut_ptr();
        assert_eq!(TIFFRGBAImageBegin(img, h_luv.as_ptr(), 1, emsg.as_mut_ptr()), 1);
        assert_eq!((*img).photometric, tags::PHOTOMETRIC_RGB);
        assert_eq!((*img).bitspersample, 8);
        assert_eq!(
            (*h_luv.as_ptr())
                .pipe
                .borrow()
                .as_ref()
                .unwrap()
                .get_field(tags::TIFFTAG_BITSPERSAMPLE)
                .and_then(|v| v.as_u16()),
            Some(8)
        );
        let mut raster = [0u32; 2];
        assert_eq!(TIFFRGBAImageGet(img, raster.as_mut_ptr(), 2, 1), 1);
        assert!(rgba_get_r(raster[1]) > rgba_get_r(raster[0]));
        TIFFRGBAImageEnd(img);

        // Pipe restored cleanly to original pre-Begin LogLuv state & clean directory.
        let pipe_ref = (*h_luv.as_ptr()).pipe.borrow();
        let pipe = pipe_ref.as_ref().unwrap();
        assert_eq!(
            pipe.get_field(tags::TIFFTAG_BITSPERSAMPLE)
                .and_then(|v| v.as_u16()),
            orig_bps
        );
        assert!(!pipe.doc().current_dir().is_dirty());
    }

    // 6. Begin failure paths: null img, null tif, missing ColorMap, OOM limit
    // SAFETY: Tests null/error guards cleanly.
    unsafe {
        assert_eq!(TIFFRGBAImageBegin(null_mut(), h_bw.as_ptr(), 0, emsg.as_mut_ptr()), 0);
        assert!(c_emsg_str(&emsg).contains("NULL"));

        let img = img_uninit.as_mut_ptr();
        assert_eq!(TIFFRGBAImageBegin(img, null_mut(), 0, emsg.as_mut_ptr()), 0);
        assert!((*img).get.is_none());

        let no_cmap = build_tiff(|p| {
            set_stripped_tags(
                p,
                2,
                1,
                8,
                1,
                tags::PHOTOMETRIC_PALETTE,
                tags::PLANARCONFIG_CONTIG,
                1,
            );
            p.write_encoded_strip(0, &[0, 0]).unwrap();
        });
        let h_no_cmap = TestHandle::open_bytes(no_cmap);
        assert_eq!(
            TIFFRGBAImageBegin(img, h_no_cmap.as_ptr(), 0, emsg.as_mut_ptr()),
            0
        );
        assert!(c_emsg_str(&emsg).contains("Colormap"));

        // OOM via max_cumulated_mem_alloc:
        // (a) 18KB CieLab LUT triggers Begin failure (after IFD open succeeds under 1024B).
        let h_oom_begin = TestHandle::open_bytes_with_opts(
            build_tiff(|p| {
                set_stripped_tags(
                    p,
                    2,
                    1,
                    8,
                    3,
                    tags::PHOTOMETRIC_CIELAB,
                    tags::PLANARCONFIG_CONTIG,
                    1,
                );
                p.write_encoded_strip(0, &[128, 0, 0, 128, 0, 0]).unwrap();
            }),
            OpenOptions::new().with_max_cumulated_mem_alloc(1024),
        );
        assert_eq!(
            TIFFRGBAImageBegin(img, h_oom_begin.as_ptr(), 1, emsg.as_mut_ptr()),
            0
        );
        assert!(c_emsg_str(&emsg).contains("limit"));

        // (b) 16x16 RGB strip (768B) passes Begin under 512B limit, then fails in Get!
        let big_rgb = build_tiff(|p| {
            set_stripped_tags(
                p,
                16,
                16,
                8,
                3,
                tags::PHOTOMETRIC_RGB,
                tags::PLANARCONFIG_CONTIG,
                16,
            );
            p.write_encoded_strip(0, &vec![0x55u8; 16 * 16 * 3]).unwrap();
        });
        let h_oom_get = TestHandle::open_bytes_with_opts(
            big_rgb,
            OpenOptions::new().with_max_single_mem_alloc(700),
        );
        assert_eq!(
            TIFFRGBAImageBegin(img, h_oom_get.as_ptr(), 1, emsg.as_mut_ptr()),
            1
        );
        let mut r_oom = [0u32; 256];
        assert_eq!(TIFFRGBAImageGet(img, r_oom.as_mut_ptr(), 16, 16), 0);
        assert!(!h_oom_get.diag.errors.is_empty());
        TIFFRGBAImageEnd(img);
    }
    let _ = SGILOGENCODE_NODITHER;
}

#[test]
fn test_get_mutations_orientations_and_closed_handle_safety() {
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut emsg = [0 as c_char; 1024];
    let bytes = make_rgb_4x3_tiff(tags::ORIENTATION_TOPLEFT);
    let mut handle = TestHandle::open_bytes(bytes);
    let mut img_uninit = MaybeUninit::<CTiffRgbaImage>::uninit();
    let img = img_uninit.as_mut_ptr();

    // SAFETY: `img` and `handle` are valid; mutations exercise caller field readback.
    unsafe {
        assert_eq!(TIFFRGBAImageBegin(img, handle.as_ptr(), 1, emsg.as_mut_ptr()), 1);

        // Mutate req_orientation -> TOPLEFT (no flip), row_offset=1, col_offset=2, read 2x2 subwindow.
        (*img).req_orientation = tags::ORIENTATION_TOPLEFT;
        (*img).row_offset = 1;
        (*img).col_offset = 2;
        let mut sub = [0u32; 4];
        assert_eq!(TIFFRGBAImageGet(img, sub.as_mut_ptr(), 2, 2), 1);
        // At (col=2, row=1): R = 10 + 2*10 + 1*50 = 80, G = 22, B = 31.
        assert_eq!(sub[0], rgba_pack(80, 22, 31, 255));
        // At (col=3, row=2): R = 10 + 3*10 + 2*50 = 140, G = 23, B = 32.
        assert_eq!(sub[3], rgba_pack(140, 23, 32, 255));

        // Mutate req_orientation to invalid 999 -> no-flip parity with source TOPLEFT.
        (*img).req_orientation = 999;
        (*img).row_offset = 0;
        (*img).col_offset = 0;
        let mut full = [0u32; 12];
        assert_eq!(TIFFRGBAImageGet(img, full.as_mut_ptr(), 4, 3), 1);
        assert_eq!(full[0], rgba_pack(10, 20, 30, 255));

        // Mutate req_orientation to BOTRIGHT -> horizontal & vertical flip.
        (*img).req_orientation = tags::ORIENTATION_BOTRIGHT;
        assert_eq!(TIFFRGBAImageGet(img, full.as_mut_ptr(), 4, 3), 1);
        assert_eq!(full[0], rgba_pack(140, 23, 32, 255));

        // 0x0 raster succeeds without touching null raster.
        assert_eq!(TIFFRGBAImageGet(img, null_mut(), 0, 0), 1);

        // Null raster with non-zero dims and w*h overflow return 0 cleanly.
        assert_eq!(TIFFRGBAImageGet(img, null_mut(), 4, 3), 0);
        assert_eq!(TIFFRGBAImageGet(img, full.as_mut_ptr(), u32::MAX, u32::MAX), 0);

        // Out-of-bounds row_offset fails cleanly.
        (*img).row_offset = 99;
        assert_eq!(TIFFRGBAImageGet(img, full.as_mut_ptr(), 4, 3), 0);
        (*img).row_offset = 0;

        // Null get / null put return 0 cleanly.
        let saved_get = (*img).get;
        let saved_put = (*img).put.contig;
        (*img).get = None;
        assert_eq!(TIFFRGBAImageGet(img, full.as_mut_ptr(), 4, 3), 0);
        (*img).get = saved_get;
        (*img).put.contig = None;
        assert_eq!(TIFFRGBAImageGet(img, full.as_mut_ptr(), 4, 3), 0);
        (*img).put.contig = saved_put;

        // Null img returns 0.
        assert_eq!(TIFFRGBAImageGet(null_mut(), full.as_mut_ptr(), 1, 1), 0);

        // Close TiffHandle BEFORE calling Get and End: must NOT UAF!
        handle.release_handle();
        assert_eq!(TIFFRGBAImageGet(img, full.as_mut_ptr(), 4, 3), 0);
        TIFFRGBAImageEnd(img);
        // Get after End returns 0 cleanly.
        assert_eq!(TIFFRGBAImageGet(img, full.as_mut_ptr(), 4, 3), 0);
    }

    // Mutated stoponerr on corrupt LZW strip: stop=1 fails (0), mutated stop=0 succeeds (1) with warning!
    let corrupt = make_corrupt_strip_tiff();
    let h_corrupt = TestHandle::open_bytes(corrupt);
    // SAFETY: `img` and `h_corrupt` are valid.
    unsafe {
        assert_eq!(
            TIFFRGBAImageBegin(img, h_corrupt.as_ptr(), 1, emsg.as_mut_ptr()),
            1
        );
        let mut buf = [0x11223344_u32; 16];
        assert_eq!(TIFFRGBAImageGet(img, buf.as_mut_ptr(), 4, 4), 0);
        (*img).stoponerr = 0;
        assert_eq!(TIFFRGBAImageGet(img, buf.as_mut_ptr(), 4, 4), 1);
        assert!(!h_corrupt.diag.warnings.is_empty());
        TIFFRGBAImageEnd(img);
    }
}

#[test]
fn test_custom_get_override_and_custom_put_chaining() {
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    struct HookCtx {
        orig_get: RgbaGetRoutine,
        orig_put_contig: TileContigRoutine,
        orig_put_separate: TileSeparateRoutine,
        custom_get_calls: usize,
        put_contig_calls: usize,
        put_separate_calls: usize,
        saw_null_alpha_plane: bool,
        unlocked_check_ok: bool,
        extra_tif: *mut TiffHandle,
    }

    static HOOK_CTX: Mutex<usize> = Mutex::new(0);

    unsafe extern "C-unwind" fn my_custom_get(
        img: *mut CTiffRgbaImage,
        raster: *mut u32,
        w: u32,
        h: u32,
    ) -> c_int {
        // SAFETY: `HOOK_CTX` holds live `HookCtx`; `img` and `extra_tif` are valid.
        unsafe {
            let ctx = &mut *(*HOOK_CTX.lock().unwrap() as *mut HookCtx);
            ctx.custom_get_calls += 1;
            // Prove neither STATE_REGISTRY nor `img->tif` pipe borrow is held during custom `get`!
            let _pipe_borrow = (*(*img).tif).pipe.borrow();
            drop(_pipe_borrow);
            let mut other_img = MaybeUninit::<CTiffRgbaImage>::uninit();
            let mut emsg = [0 as c_char; 1024];
            if TIFFRGBAImageBegin(other_img.as_mut_ptr(), ctx.extra_tif, 0, emsg.as_mut_ptr()) == 1 {
                ctx.unlocked_check_ok = true;
                TIFFRGBAImageEnd(other_img.as_mut_ptr());
            }
            // Chain back into default `get`.
            ctx.orig_get.unwrap()(img, raster, w, h)
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe extern "C-unwind" fn my_put_contig(
        img: *mut CTiffRgbaImage,
        cp: *mut u32,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        fromskew: i32,
        toskew: i32,
        pp: *mut u8,
    ) {
        // SAFETY: `HOOK_CTX` holds live `HookCtx`; arguments came from `CustomPutHook`.
        unsafe {
            let ctx = &mut *(*HOOK_CTX.lock().unwrap() as *mut HookCtx);
            ctx.put_contig_calls += 1;
            // Prove `STATE_REGISTRY` is NOT locked by opening/ending a different CTiffRgbaImage.
            let mut other_img = MaybeUninit::<CTiffRgbaImage>::uninit();
            let mut emsg = [0 as c_char; 1024];
            if TIFFRGBAImageBegin(other_img.as_mut_ptr(), ctx.extra_tif, 0, emsg.as_mut_ptr()) == 1 {
                ctx.unlocked_check_ok = true;
                TIFFRGBAImageEnd(other_img.as_mut_ptr());
            }
            // Chain into default `put.contig` directly on `cp`.
            ctx.orig_put_contig.unwrap()(img, cp, x, y, w, h, fromskew, toskew, pp);
            // Also chain into a separate scratch buffer with vertical flip (`toskew < 0`).
            if w > 0 && h > 0 {
                let mut scratch = vec![0u32; (w * h) as usize];
                let last_row = scratch.as_mut_ptr().add(((h - 1) * w) as usize);
                ctx.orig_put_contig.unwrap()(
                    img,
                    last_row,
                    0,
                    h - 1,
                    w,
                    h,
                    fromskew,
                    -(2 * (w as i32)),
                    pp,
                );
                assert_ne!(scratch[0], 0);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe extern "C-unwind" fn my_put_separate(
        img: *mut CTiffRgbaImage,
        cp: *mut u32,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        fromskew: i32,
        toskew: i32,
        r: *mut u8,
        g: *mut u8,
        b: *mut u8,
        a: *mut u8,
    ) {
        // SAFETY: `HOOK_CTX` holds live `HookCtx`; arguments came from `CustomPutHook`.
        unsafe {
            let ctx = &mut *(*HOOK_CTX.lock().unwrap() as *mut HookCtx);
            ctx.put_separate_calls += 1;
            if a.is_null() {
                ctx.saw_null_alpha_plane = true;
            }
            ctx.orig_put_separate.unwrap()(img, cp, x, y, w, h, fromskew, toskew, r, g, b, a);
        }
    }

    let h_main = TestHandle::open_bytes(make_rgb_4x3_tiff(tags::ORIENTATION_TOPLEFT));
    let h_extra = TestHandle::open_bytes(make_rgb_4x3_tiff(tags::ORIENTATION_TOPLEFT));
    let sep_bytes = build_tiff(|p| {
        set_stripped_tags(
            p,
            4,
            2,
            8,
            3,
            tags::PHOTOMETRIC_RGB,
            tags::PLANARCONFIG_SEPARATE,
            2,
        );
        p.write_encoded_strip(0, &[10, 20, 30, 40, 11, 21, 31, 41]).unwrap();
        p.write_encoded_strip(1, &[50, 60, 70, 80, 51, 61, 71, 81]).unwrap();
        p.write_encoded_strip(2, &[90, 100, 110, 120, 91, 101, 111, 121])
            .unwrap();
    });
    let h_sep = TestHandle::open_bytes(sep_bytes);

    let mut ctx = HookCtx {
        orig_get: None,
        orig_put_contig: None,
        orig_put_separate: None,
        custom_get_calls: 0,
        put_contig_calls: 0,
        put_separate_calls: 0,
        saw_null_alpha_plane: false,
        unlocked_check_ok: false,
        extra_tif: h_extra.as_ptr(),
    };
    *HOOK_CTX.lock().unwrap() = &mut ctx as *mut HookCtx as usize;

    let mut emsg = [0 as c_char; 1024];
    let mut img_uninit = MaybeUninit::<CTiffRgbaImage>::uninit();
    let img = img_uninit.as_mut_ptr();

    // SAFETY: Valid `CTiffRgbaImage` and `HookCtx` lifetime covers all callbacks.
    unsafe {
        // 1. Contig custom `get` + custom `put.contig` chaining.
        assert_eq!(TIFFRGBAImageBegin(img, h_main.as_ptr(), 1, emsg.as_mut_ptr()), 1);
        ctx.orig_get = (*img).get;
        ctx.orig_put_contig = (*img).put.contig;
        (*img).get = Some(my_custom_get);
        (*img).put.contig = Some(my_put_contig);
        (*img).req_orientation = tags::ORIENTATION_TOPLEFT;
        let mut raster = [0u32; 12];
        assert_eq!(TIFFRGBAImageGet(img, raster.as_mut_ptr(), 4, 3), 1);
        assert_eq!(ctx.custom_get_calls, 1);
        assert!(ctx.put_contig_calls >= 2);
        assert!(ctx.unlocked_check_ok);
        assert_eq!(raster[0], rgba_pack(10, 20, 30, 255));
        assert_eq!(raster[11], rgba_pack(140, 23, 32, 255));

        // Direct fallback call to `orig_put_contig` outside `CustomPutHook`.
        let mut single_px = [0u32; 1];
        let mut rgb_src = [77u8, 88, 99];
        ctx.orig_put_contig.unwrap()(
            img,
            single_px.as_mut_ptr(),
            0,
            0,
            1,
            1,
            0,
            0,
            rgb_src.as_mut_ptr(),
        );
        assert_eq!(single_px[0], rgba_pack(77, 88, 99, 255));
        // Direct fallback error path (null cp when w/h > 0).
        ctx.orig_put_contig.unwrap()(img, null_mut(), 0, 0, 1, 1, 0, 0, rgb_src.as_mut_ptr());
        assert!(!h_main.diag.errors.is_empty());

        TIFFRGBAImageEnd(img);

        // 2. Separate-plane custom `put.separate` + chaining + null alpha plane verification.
        assert_eq!(TIFFRGBAImageBegin(img, h_sep.as_ptr(), 1, emsg.as_mut_ptr()), 1);
        assert_eq!((*img).is_contig, 0);
        ctx.orig_put_separate = (*img).put.separate;
        (*img).put.separate = Some(my_put_separate);
        (*img).req_orientation = tags::ORIENTATION_TOPLEFT;
        let mut sep_raster = [0u32; 8];
        assert_eq!(TIFFRGBAImageGet(img, sep_raster.as_mut_ptr(), 4, 2), 1);
        assert_eq!(ctx.put_separate_calls, 1);
        assert!(ctx.saw_null_alpha_plane);
        assert_eq!(sep_raster[0], rgba_pack(10, 50, 90, 255));
        assert_eq!(sep_raster[7], rgba_pack(41, 81, 121, 255));

        // Direct fallback call to `orig_put_separate` outside `CustomPutHook`.
        let mut single_sep = [0u32; 1];
        let (mut r0, mut g0, mut b0) = ([11u8], [22u8], [33u8]);
        ctx.orig_put_separate.unwrap()(
            img,
            single_sep.as_mut_ptr(),
            0,
            0,
            1,
            1,
            0,
            0,
            r0.as_mut_ptr(),
            g0.as_mut_ptr(),
            b0.as_mut_ptr(),
            null_mut(),
        );
        assert_eq!(single_sep[0], rgba_pack(11, 22, 33, 255));
        TIFFRGBAImageEnd(img);
    }
    *HOOK_CTX.lock().unwrap() = 0;
}

#[test]
fn test_read_rgba_image_oriented_strip_and_tile_ext() {
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // 1. TIFFReadRGBAImage & TIFFReadRGBAImageOriented
    let rgb_bytes = make_rgb_4x3_tiff(tags::ORIENTATION_TOPLEFT);
    let h_img = TestHandle::open_bytes(rgb_bytes);
    let mut raster = [0u32; 12];

    // SAFETY: `h_img` and `raster` are valid.
    unsafe {
        // Default BOTLEFT flips vertically: row 0 of output is source row 2!
        assert_eq!(TIFFReadRGBAImage(h_img.as_ptr(), 4, 3, raster.as_mut_ptr(), 1), 1);
        assert_eq!(raster[0], rgba_pack(110, 20, 32, 255));
        assert_eq!(raster[8], rgba_pack(10, 20, 30, 255));

        // Explicit TOPLEFT gives unflipped layout.
        assert_eq!(
            TIFFReadRGBAImageOriented(
                h_img.as_ptr(),
                4,
                3,
                raster.as_mut_ptr(),
                c_int::from(tags::ORIENTATION_TOPLEFT),
                1
            ),
            1
        );
        assert_eq!(raster[0], rgba_pack(10, 20, 30, 255));
        assert_eq!(raster[8], rgba_pack(110, 20, 32, 255));

        // Invalid orientation 0 -> no flip parity with source TOPLEFT.
        assert_eq!(
            TIFFReadRGBAImageOriented(h_img.as_ptr(), 4, 3, raster.as_mut_ptr(), 0, 1),
            1
        );
        assert_eq!(raster[0], rgba_pack(10, 20, 30, 255));

        // Null / overflow / closed error checks.
        assert_eq!(TIFFReadRGBAImage(null_mut(), 4, 3, raster.as_mut_ptr(), 1), 0);
        assert_eq!(TIFFReadRGBAImage(h_img.as_ptr(), 4, 3, null_mut(), 1), 0);
        assert_eq!(
            TIFFReadRGBAImageOriented(h_img.as_ptr(), u32::MAX, u32::MAX, raster.as_mut_ptr(), 1, 1),
            0
        );
        assert_eq!(TIFFReadRGBAImage(h_img.as_ptr(), 0, 0, null_mut(), 1), 1);
    }

    // 2. TIFFReadRGBAStrip & TIFFReadRGBAStripExt (partial last strip + corrupt stop=0/1)
    // SAFETY: `h_img` and `strip_buf` are valid.
    unsafe {
        let mut strip_s0 = [0u32; 8]; // 4x2 strip 0
        assert_eq!(TIFFReadRGBAStrip(h_img.as_ptr(), 0, strip_s0.as_mut_ptr()), 1);
        // BotLeft: raster row 0 = src row 1, raster row 1 = src row 0.
        assert_eq!(strip_s0[0], rgba_pack(60, 20, 31, 255));
        assert_eq!(strip_s0[4], rgba_pack(10, 20, 30, 255));

        let mut strip_s1 = [0u32; 4]; // 4x1 partial final strip
        assert_eq!(TIFFReadRGBAStripExt(h_img.as_ptr(), 2, strip_s1.as_mut_ptr(), 1), 1);
        assert_eq!(strip_s1[0], rgba_pack(110, 20, 32, 255));

        // Unaligned row (1 % 2 != 0) & out-of-range row (4 >= 3) & null checks fail cleanly.
        assert_eq!(TIFFReadRGBAStrip(h_img.as_ptr(), 1, strip_s0.as_mut_ptr()), 0);
        assert_eq!(TIFFReadRGBAStrip(h_img.as_ptr(), 4, strip_s0.as_mut_ptr()), 0);
        assert_eq!(TIFFReadRGBAStrip(null_mut(), 0, strip_s0.as_mut_ptr()), 0);
        assert_eq!(TIFFReadRGBAStrip(h_img.as_ptr(), 0, null_mut()), 0);
    }

    let h_corrupt_strip = TestHandle::open_bytes(make_corrupt_strip_tiff());
    // SAFETY: Valid handle and 4x2 strip buffer.
    unsafe {
        let mut s_buf = [0xDEAD0001_u32; 8];
        assert_eq!(TIFFReadRGBAStripExt(h_corrupt_strip.as_ptr(), 2, s_buf.as_mut_ptr(), 1), 0);
        assert_eq!(TIFFReadRGBAStrip(h_corrupt_strip.as_ptr(), 2, s_buf.as_mut_ptr()), 1);
    }

    // 3. TIFFReadRGBATile & TIFFReadRGBATileExt (6x3 image with 4x2 tiles -> partial edge tile zero-fill!)
    let tiled_bytes = build_tiff(|p| {
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![6]))
            .unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![3]))
            .unwrap();
        p.set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![4]))
            .unwrap();
        p.set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![2]))
            .unwrap();
        p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))
            .unwrap();
        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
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
        p.set_field(
            tags::TIFFTAG_ORIENTATION,
            TagValue::Short(vec![tags::ORIENTATION_TOPLEFT]),
        )
        .unwrap();
        // 4 tiles: (0,0), (4,0), (0,2), (4,2); each tile is 4x2x3 = 24 bytes.
        for t in 0..4u32 {
            let mut tile = vec![0u8; 24];
            for y in 0..2u8 {
                for x in 0..4u8 {
                    let idx = (y as usize * 4 + x as usize) * 3;
                    tile[idx] = (t as u8) * 50 + x * 5 + 10;
                    tile[idx + 1] = y * 20 + 1;
                    tile[idx + 2] = 77;
                }
            }
            p.write_encoded_tile(t, &tile).unwrap();
        }
    });
    let h_tile = TestHandle::open_bytes(tiled_bytes);
    // SAFETY: `h_tile`, `h_img`, and buffers are valid.
    unsafe {
        // Calling ReadRGBATile on stripped file and ReadRGBAStrip on tiled file both fail cleanly.
        let mut tile_buf = [0xDEADBEEF_u32; 8];
        assert_eq!(TIFFReadRGBATile(h_img.as_ptr(), 0, 0, tile_buf.as_mut_ptr()), 0);
        assert_eq!(TIFFReadRGBAStrip(h_tile.as_ptr(), 0, tile_buf.as_mut_ptr()), 0);

        // Edge tile at col=4, row=2: valid extent is 2x1 within 4x2 tile!
        // BotLeft layout: top raster row (y=0, cols 0..4) is zero-padded;
        // bottom raster row (y=1, cols 0..2) holds tile row 0 (tile 3: R = 150 + x*5 + 10, G = 1, B = 77), cols 2..4 = 0!
        assert_eq!(
            TIFFReadRGBATileExt(h_tile.as_ptr(), 4, 2, tile_buf.as_mut_ptr(), 1),
            1
        );
        assert_eq!(&tile_buf[0..4], &[0, 0, 0, 0]);
        assert_eq!(tile_buf[4], rgba_pack(160, 1, 77, 255));
        assert_eq!(tile_buf[5], rgba_pack(165, 1, 77, 255));
        assert_eq!(&tile_buf[6..8], &[0, 0]);

        // Unaligned, out-of-range, > i32::MAX offset, and null checks.
        assert_eq!(TIFFReadRGBATile(h_tile.as_ptr(), 2, 0, tile_buf.as_mut_ptr()), 0);
        assert_eq!(TIFFReadRGBATile(h_tile.as_ptr(), 8, 0, tile_buf.as_mut_ptr()), 0);
        assert_eq!(TIFFReadRGBATileExt(h_tile.as_ptr(), u32::MAX, 0, tile_buf.as_mut_ptr(), 1), 0);
        assert_eq!(TIFFReadRGBATileExt(h_tile.as_ptr(), 0, u32::MAX, tile_buf.as_mut_ptr(), 1), 0);
        assert_eq!(TIFFReadRGBATile(null_mut(), 0, 0, tile_buf.as_mut_ptr()), 0);
        assert_eq!(TIFFReadRGBATile(h_tile.as_ptr(), 0, 0, null_mut()), 0);
    }

    let h_corrupt_tile = TestHandle::open_bytes(make_corrupt_tile_tiff());
    // SAFETY: Valid handle and 4x4 tile buffer.
    unsafe {
        let mut t_buf = [0xDEAD0001_u32; 16];
        assert_eq!(TIFFReadRGBATileExt(h_corrupt_tile.as_ptr(), 4, 0, t_buf.as_mut_ptr(), 1), 0);
        assert_eq!(TIFFReadRGBATile(h_corrupt_tile.as_ptr(), 4, 0, t_buf.as_mut_ptr()), 1);
    }

    // Corrupt stripped image via TIFFReadRGBAImageOriented(stop=1), plus closed/borrowed/unsupported
    // error branches across ReadRGBAImageOriented, ReadRGBAStripExt, ReadRGBATileExt.
    let h_corrupt_img = TestHandle::open_bytes(make_corrupt_strip_tiff());
    let h_closed = TestHandle::empty_closed();
    let bad_24_strip = build_tiff(|p| {
        set_stripped_tags(
            p,
            2,
            2,
            24,
            1,
            tags::PHOTOMETRIC_MINISBLACK,
            tags::PLANARCONFIG_CONTIG,
            2,
        );
        p.write_raw_strip(0, &[0u8; 12]).unwrap();
    });
    let h_bad_strip = TestHandle::open_bytes(bad_24_strip);
    let bad_24_tile = build_tiff(|p| {
        p.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![2]))
            .unwrap();
        p.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2]))
            .unwrap();
        p.set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![4]))
            .unwrap();
        p.set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![4]))
            .unwrap();
        p.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![24]))
            .unwrap();
        p.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]))
            .unwrap();
        p.set_field(
            tags::TIFFTAG_PHOTOMETRIC,
            TagValue::Short(vec![tags::PHOTOMETRIC_MINISBLACK]),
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
        p.write_raw_tile(0, &[0u8; 48]).unwrap();
    });
    let h_bad_tile = TestHandle::open_bytes(bad_24_tile);

    // SAFETY: Tests null/closed/borrowed/unsupported/overflow paths safely.
    unsafe {
        let mut r = [0u32; 16];
        assert_eq!(TIFFReadRGBAImageOriented(h_corrupt_img.as_ptr(), 4, 4, r.as_mut_ptr(), 1, 1), 0);
        assert_eq!(TIFFReadRGBAImageOriented(h_img.as_ptr(), 1 << 31, 1 << 30, r.as_mut_ptr(), 1, 1), 0);
        assert_eq!(TIFFReadRGBAImageOriented(h_closed.as_ptr(), 4, 4, r.as_mut_ptr(), 1, 1), 0);
        assert_eq!(TIFFReadRGBAStripExt(h_closed.as_ptr(), 0, r.as_mut_ptr(), 1), 0);
        assert_eq!(TIFFReadRGBATileExt(h_closed.as_ptr(), 0, 0, r.as_mut_ptr(), 1), 0);
        assert_eq!(TIFFReadRGBAImageOriented(h_bad_strip.as_ptr(), 2, 2, r.as_mut_ptr(), 1, 1), 0);
        assert_eq!(TIFFReadRGBAStripExt(h_bad_strip.as_ptr(), 0, r.as_mut_ptr(), 1), 0);
        assert_eq!(TIFFReadRGBAStripExt(h_img.as_ptr(), u32::MAX, r.as_mut_ptr(), 1), 0);
        assert_eq!(TIFFReadRGBATileExt(h_bad_tile.as_ptr(), 0, 0, r.as_mut_ptr(), 1), 0);

        let _borrowed = (*h_img.as_ptr()).pipe.borrow_mut();
        assert_eq!(TIFFReadRGBAImageOriented(h_img.as_ptr(), 4, 3, r.as_mut_ptr(), 1, 1), 0);
        assert_eq!(TIFFReadRGBAStripExt(h_img.as_ptr(), 0, r.as_mut_ptr(), 1), 0);
        assert_eq!(TIFFReadRGBATileExt(h_img.as_ptr(), 0, 0, r.as_mut_ptr(), 1), 0);
    }
}

#[test]
fn test_reentrant_hooks_fallback_put_variants_and_null_guards() {
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut emsg = [0 as c_char; 1024];

    // 1. Separate RGBA (4 planes with alpha) + custom put.separate + re-entrant End inside put!
    let sep_rgba = build_tiff(|p| {
        set_stripped_tags(
            p,
            2,
            1,
            8,
            4,
            tags::PHOTOMETRIC_RGB,
            tags::PLANARCONFIG_SEPARATE,
            1,
        );
        p.set_field(
            tags::TIFFTAG_EXTRASAMPLES,
            TagValue::Short(vec![tags::EXTRASAMPLE_ASSOCALPHA]),
        )
        .unwrap();
        p.write_encoded_strip(0, &[10, 20]).unwrap();
        p.write_encoded_strip(1, &[30, 40]).unwrap();
        p.write_encoded_strip(2, &[50, 60]).unwrap();
        p.write_encoded_strip(3, &[200, 255]).unwrap();
    });
    let h_sep_rgba = TestHandle::open_bytes(sep_rgba);

    static SAVED_SEP: Mutex<TileSeparateRoutine> = Mutex::new(None);
    #[allow(clippy::too_many_arguments)]
    unsafe extern "C-unwind" fn reentrant_end_sep_put(
        img: *mut CTiffRgbaImage,
        cp: *mut u32,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        fromskew: i32,
        toskew: i32,
        r: *mut u8,
        g: *mut u8,
        b: *mut u8,
        a: *mut u8,
    ) {
        // SAFETY: `SAVED_SEP` holds `c_default_put_separate`; `img` and plane ptrs are valid.
        unsafe {
            assert!(!a.is_null());
            let f = *SAVED_SEP.lock().unwrap();
            f.unwrap()(img, cp, x, y, w, h, fromskew, toskew, r, g, b, a);
            // Trigger chained error path with invalid null cp and non-zero dims (swallowed into chained_err).
            f.unwrap()(img, null_mut(), 0, 0, 1, 1, 0, 0, r, g, b, a);
            // Trigger re-entrant Begin cleanup while Get is active (pipe already borrowed -> returns 0),
            // followed by re-entrant End.
            let mut local_emsg = [0 as c_char; 1024];
            assert_eq!(TIFFRGBAImageBegin(img, (*img).tif, 0, local_emsg.as_mut_ptr()), 0);
            TIFFRGBAImageEnd(img);
        }
    }

    let mut img_uninit = MaybeUninit::<CTiffRgbaImage>::uninit();
    let img = img_uninit.as_mut_ptr();

    // SAFETY: `img` and `h_sep_rgba` are valid.
    unsafe {
        // Default separate-plane `put.separate` path (unmodified sentinel pointer).
        assert_eq!(TIFFRGBAImageBegin(img, h_sep_rgba.as_ptr(), 1, emsg.as_mut_ptr()), 1);
        let mut default_out = [0u32; 2];
        assert_eq!(TIFFRGBAImageGet(img, default_out.as_mut_ptr(), 2, 1), 1);
        assert_eq!(default_out, [rgba_pack(10, 30, 50, 200), rgba_pack(20, 40, 60, 255)]);
        TIFFRGBAImageEnd(img);

        assert_eq!(TIFFRGBAImageBegin(img, h_sep_rgba.as_ptr(), 1, emsg.as_mut_ptr()), 1);
        let mut out = [0u32; 2];
        // Test raster byte-count `usize` overflow (2^31 * 2^31 * 4 = 2^64) in checked_raster_slice.
        assert_eq!(TIFFRGBAImageGet(img, out.as_mut_ptr(), 1 << 31, 1 << 31), 0);

        *SAVED_SEP.lock().unwrap() = (*img).put.separate;
        (*img).put.separate = Some(reentrant_end_sep_put);
        // Fails because reentrant_end_sep_put triggered chained_err via null cp!
        assert_eq!(TIFFRGBAImageGet(img, out.as_mut_ptr(), 2, 1), 0);
        // StateRestorer::drop cleared C buffer pointers (`#7`); subsequent Get fails cleanly via global handler.
        assert!((*img).redcmap.is_null() && (*img).bwmap.is_null() && (*img).palmap.is_null());
        assert!((*img).ycbcr.is_null() && (*img).cielab.is_null() && (*img).bitdepth16_to_8.is_null());
        assert_eq!(TIFFRGBAImageGet(img, out.as_mut_ptr(), 2, 1), 0);
        // Ended/unregistered non-null `img` with dummy `get`/`put` routes via global error handler (`#7`).
        let mut stale_img: CTiffRgbaImage = std::mem::zeroed();
        stale_img.get = Some(c_default_rgba_get);
        stale_img.put.contig = Some(c_default_put_contig);
        assert_eq!(TIFFRGBAImageGet(&raw mut stale_img, out.as_mut_ptr(), 0, 0), 0);
    }

    // 2. Direct c_default_rgba_get when put is None + chained error from c_default_put_contig
    static SAVED_CONTIG: Mutex<TileContigRoutine> = Mutex::new(None);
    #[allow(clippy::too_many_arguments)]
    unsafe extern "C-unwind" fn err_contig_put(
        img: *mut CTiffRgbaImage,
        cp: *mut u32,
        x: u32,
        y: u32,
        _w: u32,
        _h: u32,
        _fromskew: i32,
        _toskew: i32,
        pp: *mut u8,
    ) {
        // SAFETY: `SAVED_CONTIG` holds `c_default_put_contig`; tests external slice, 0x0, and null-cp errors.
        unsafe {
            let f = *SAVED_CONTIG.lock().unwrap();
            let mut ext_px = [11u8, 22, 33];
            f.unwrap()(img, cp, x, y, 1, 1, 0, 0, ext_px.as_mut_ptr());
            f.unwrap()(img, null_mut(), 0, 0, 0, 0, 0, 0, null_mut());
            f.unwrap()(img, null_mut(), 0, 0, 1, 1, 0, 0, pp);
        }
    }
    let h_rgb = TestHandle::open_bytes(make_rgb_4x3_tiff(tags::ORIENTATION_TOPLEFT));
    // SAFETY: Tests direct `c_default_rgba_get` and null `put` guards.
    unsafe {
        assert_eq!(TIFFRGBAImageBegin(img, h_rgb.as_ptr(), 1, emsg.as_mut_ptr()), 1);
        let orig_get = (*img).get.unwrap();
        let saved_put = (*img).put.contig;
        *SAVED_CONTIG.lock().unwrap() = saved_put;
        (*img).put.contig = None;
        assert_eq!(orig_get(img, null_mut(), 0, 0), 0);

        (*img).put.contig = Some(err_contig_put);
        let mut r = [0u32; 12];
        assert_eq!(TIFFRGBAImageGet(img, r.as_mut_ptr(), 4, 3), 0);

        // Mutably borrowed pipe during Begin and Get.
        (*img).put.contig = saved_put;
        {
            let _b = (*h_rgb.as_ptr()).pipe.borrow_mut();
            assert_eq!(TIFFRGBAImageGet(img, r.as_mut_ptr(), 4, 3), 0);
            let mut img2 = MaybeUninit::<CTiffRgbaImage>::uninit();
            assert_eq!(TIFFRGBAImageBegin(img2.as_mut_ptr(), h_rgb.as_ptr(), 0, emsg.as_mut_ptr()), 0);
        }
        assert_eq!(orig_get(null_mut(), r.as_mut_ptr(), 1, 1), 0);
        TIFFRGBAImageEnd(img);
    }

    // 3. Direct fallback c_default_put_contig / c_default_put_separate for 1-bit, YCbCr [2,2],
    //    and separate YCbCr [1,1] (covering expected_contig_bytes / expected_separate_bytes).
    let bw1 = build_tiff(|p| {
        set_stripped_tags(p, 8, 1, 1, 1, tags::PHOTOMETRIC_MINISBLACK, tags::PLANARCONFIG_CONTIG, 1);
        p.write_encoded_strip(0, &[0x80]).unwrap();
    });
    let h_bw1 = TestHandle::open_bytes(bw1);
    let ycbcr_c = build_tiff(|p| {
        set_stripped_tags(p, 2, 2, 8, 3, tags::PHOTOMETRIC_YCBCR, tags::PLANARCONFIG_CONTIG, 2);
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2])).unwrap();
        p.write_raw_strip(0, &[200, 200, 200, 200, 128, 128]).unwrap();
    });
    let h_yc = TestHandle::open_bytes(ycbcr_c);
    let ycbcr_s = build_tiff(|p| {
        set_stripped_tags(p, 2, 1, 8, 3, tags::PHOTOMETRIC_YCBCR, tags::PLANARCONFIG_SEPARATE, 1);
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![1, 1])).unwrap();
        p.write_encoded_strip(0, &[200, 200]).unwrap();
        p.write_encoded_strip(1, &[128, 128]).unwrap();
        p.write_encoded_strip(2, &[128, 128]).unwrap();
    });
    let h_ys = TestHandle::open_bytes(ycbcr_s);

    // SAFETY: Tests direct fallback `c_default_put_*` calls with valid local source/dest buffers.
    unsafe {
        assert_eq!(TIFFRGBAImageBegin(img, h_bw1.as_ptr(), 1, emsg.as_mut_ptr()), 1);
        let mut out_bw = [0u32; 8];
        let mut src_bw = [0x80u8];
        (*img).put.contig.unwrap()(img, out_bw.as_mut_ptr(), 0, 0, 8, 1, 0, 0, src_bw.as_mut_ptr());
        assert_eq!(out_bw[0], rgba_pack(255, 255, 255, 255));
        assert_eq!(out_bw[1], rgba_pack(0, 0, 0, 255));
        // Null img guard, null cp, negative stride, and raster-span overflow on fallback c_default_put_contig.
        (*img).put.contig.unwrap()(null_mut(), out_bw.as_mut_ptr(), 0, 0, 1, 1, 0, 0, src_bw.as_mut_ptr());
        (*img).put.contig.unwrap()(img, null_mut(), 0, 0, 1, 1, 0, 0, src_bw.as_mut_ptr());
        (*img).put.contig.unwrap()(img, out_bw.as_mut_ptr(), 0, 0, 1, 1, -2, 0, src_bw.as_mut_ptr());
        (*img).put.contig.unwrap()(
            img,
            out_bw.as_mut_ptr(),
            0,
            0,
            u32::MAX,
            u32::MAX,
            0,
            0,
            src_bw.as_mut_ptr(),
        );
        TIFFRGBAImageEnd(img);

        assert_eq!(TIFFRGBAImageBegin(img, h_yc.as_ptr(), 1, emsg.as_mut_ptr()), 1);
        let mut out_yc = [0u32; 4];
        let mut src_yc = [200u8, 200, 200, 200, 128, 128];
        (*img).put.contig.unwrap()(img, out_yc.as_mut_ptr(), 0, 0, 2, 2, 0, 0, src_yc.as_mut_ptr());
        assert!(rgba_get_r(out_yc[0]) >= 198);
        TIFFRGBAImageEnd(img);

        assert_eq!(TIFFRGBAImageBegin(img, h_ys.as_ptr(), 1, emsg.as_mut_ptr()), 1);
        let mut out_ys = [0u32; 2];
        let (mut py, mut pcb, mut pcr) = ([200u8, 200], [128u8, 128], [128u8, 128]);
        // Zero-width fallback call with non-null plane ptrs exercises empty expected_separate_bytes & resolve_src_slice.
        (*img).put.separate.unwrap()(
            img,
            out_ys.as_mut_ptr(),
            0,
            0,
            0,
            1,
            0,
            0,
            py.as_mut_ptr(),
            pcb.as_mut_ptr(),
            pcr.as_mut_ptr(),
            null_mut(),
        );
        (*img).put.separate.unwrap()(
            img,
            out_ys.as_mut_ptr(),
            0,
            0,
            2,
            1,
            0,
            0,
            py.as_mut_ptr(),
            pcb.as_mut_ptr(),
            pcr.as_mut_ptr(),
            null_mut(),
        );
        assert!(rgba_get_r(out_ys[0]) >= 198);
        // Null img guard, null cp error, negative stride, and null separate `put` check via orig_get.
        (*img).put.separate.unwrap()(
            null_mut(),
            out_ys.as_mut_ptr(),
            0,
            0,
            1,
            1,
            0,
            0,
            py.as_mut_ptr(),
            pcb.as_mut_ptr(),
            pcr.as_mut_ptr(),
            null_mut(),
        );
        (*img).put.separate.unwrap()(
            img,
            null_mut(),
            0,
            0,
            1,
            1,
            0,
            0,
            py.as_mut_ptr(),
            pcb.as_mut_ptr(),
            pcr.as_mut_ptr(),
            null_mut(),
        );
        (*img).put.separate.unwrap()(
            img,
            out_ys.as_mut_ptr(),
            0,
            0,
            1,
            1,
            -2,
            0,
            py.as_mut_ptr(),
            pcb.as_mut_ptr(),
            pcr.as_mut_ptr(),
            null_mut(),
        );
        let orig_get = (*img).get.unwrap();
        (*img).put.separate = None;
        assert_eq!(orig_get(img, null_mut(), 0, 0), 0);
        TIFFRGBAImageEnd(img);
        // Fallback c_default_put_* after End returns cleanly as no-op.
        c_default_put_contig(img, out_ys.as_mut_ptr(), 0, 0, 1, 1, 0, 0, py.as_mut_ptr());
        c_default_put_separate(
            img,
            out_ys.as_mut_ptr(),
            0,
            0,
            1,
            1,
            0,
            0,
            py.as_mut_ptr(),
            pcb.as_mut_ptr(),
            pcr.as_mut_ptr(),
            null_mut(),
        );
    }
}
