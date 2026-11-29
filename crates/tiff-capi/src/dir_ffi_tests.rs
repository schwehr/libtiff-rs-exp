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
use std::ptr::{null, null_mut};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, PoisonError};
use tiff_codecs::pipeline::TiffPipeline;
use tiff_codecs::registry::CodecRegistry;
use tiff_core::alloc::OpenOptions;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::{
    EXIFTAG_ISOSPEED, GPSTAG_VERSIONID, TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION,
    TIFFTAG_EXIFIFD, TIFFTAG_GPSIFD, TIFFTAG_IMAGELENGTH, TIFFTAG_IMAGEWIDTH,
    TIFFTAG_PHOTOMETRIC, TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLESPERPIXEL, TIFFTAG_SUBFILETYPE,
    TIFFTAG_TILELENGTH, TIFFTAG_TILEWIDTH,
};
use tiff_io::directory::TiffDocument;
use tiff_io::stream::{ClientCallbackIo, ClientIoOps, SeekOrigin};
use tiff_io::tag_value::TagValue;

use crate::handle::{CapiDiagnosticHandler, ClientProcs, HandleOpenOpts, TiffHandle};
use crate::DIAG_HANDLER_TEST_LOCK;

struct SharedMemOps {
    buf: Arc<Mutex<Vec<u8>>>,
    pos: u64,
}

impl ClientIoOps for SharedMemOps {
    fn read(&mut self, buf: &mut [u8]) -> TiffResult<usize> {
        let data = self.buf.lock().expect("mem lock");
        let start = self.pos as usize;
        if start >= data.len() {
            return Ok(0);
        }
        let avail = (data.len() - start).min(buf.len());
        buf[..avail].copy_from_slice(&data[start..start + avail]);
        self.pos += avail as u64;
        Ok(avail)
    }

    fn write(&mut self, data: &[u8]) -> TiffResult<usize> {
        let mut backing = self.buf.lock().expect("mem lock");
        let start = self.pos as usize;
        let end = start + data.len();
        if end > backing.len() {
            backing.resize(end, 0);
        }
        backing[start..end].copy_from_slice(data);
        self.pos = end as u64;
        Ok(data.len())
    }

    fn seek(&mut self, offset: u64, origin: SeekOrigin) -> TiffResult<u64> {
        let backing = self.buf.lock().expect("mem lock");
        let base: i128 = match origin {
            SeekOrigin::Start => 0,
            SeekOrigin::Current => self.pos as i128,
            SeekOrigin::End => backing.len() as i128,
        };
        let next = base + i128::from(offset as i64);
        if next < 0 {
            return Err(TiffError::Io {
                kind: std::io::ErrorKind::InvalidInput,
                message: "negative seek".into(),
            });
        }
        self.pos = next as u64;
        Ok(self.pos)
    }

    fn size(&mut self) -> TiffResult<u64> {
        Ok(self.buf.lock().expect("mem lock").len() as u64)
    }

    fn close(&mut self) -> TiffResult<()> {
        Ok(())
    }
}

fn open_shared_handle(buf: Arc<Mutex<Vec<u8>>>, mode: &str) -> *mut TiffHandle {
    let client_io = ClientCallbackIo::new(Box::new(SharedMemOps { buf, pos: 0 }), "dir_mem");
    let clientdata = Arc::new(AtomicUsize::new(0));
    let slot = Arc::new(AtomicUsize::new(0));
    let diag = Arc::new(CapiDiagnosticHandler::new(
        Arc::clone(&slot),
        Arc::clone(&clientdata),
        HandleOpenOpts::default(),
    ));
    let raw_mode = if mode == "r" { 0 } else { 2 };
    let doc = TiffDocument::open_client(
        client_io,
        mode,
        OpenOptions::default(),
        diag,
        Some(CodecRegistry::default_registry().as_factory()),
        0,
        None,
    )
    .expect("open doc");
    let pipe = TiffPipeline::from_document(doc, CodecRegistry::default_registry().clone());
    let ptr = Box::into_raw(Box::new(TiffHandle::new(
        "dir_mem",
        raw_mode,
        -1,
        clientdata,
        slot,
        ClientProcs::default(),
        HandleOpenOpts::default(),
        Some(pipe),
    )));
    // SAFETY: `ptr` was just allocated on heap.
    unsafe { (*ptr).bind_self_ptr(ptr) };
    ptr
}

fn populate_basic_image(tif: *mut TiffHandle, w: u32, h: u32, val: u8) {
    // SAFETY: Caller owns valid writable `tif`.
    let handle = unsafe { &*tif };
    let mut pipe_ref = handle.pipe.borrow_mut();
    let pipe = pipe_ref.as_mut().expect("pipe");
    pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w]))
        .expect("w");
    pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h]))
        .expect("h");
    pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))
        .expect("bps");
    pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]))
        .expect("spp");
    pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![1]))
        .expect("comp");
    pipe.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![1]))
        .expect("photo");
    pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![h]))
        .expect("rps");
    let strip = vec![val; (w * h) as usize];
    pipe.write_encoded_strip(0, &strip).expect("write strip");
}

#[test]
fn test_multi_dir_navigation_checkpoint_rewrite_and_unlink() {
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let buf = Arc::new(Mutex::new(Vec::new()));
    let wtif = open_shared_handle(Arc::clone(&buf), "w");

    // Write 3 directories using CreateDirectory / CheckpointDirectory / WriteDirectory.
    populate_basic_image(wtif, 4, 2, 0x11);
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFCheckpointDirectory(wtif) }, 1);
    // SAFETY: Valid `wtif`.
    assert_ne!(unsafe { TIFFCurrentDirOffset(wtif) }, 0);
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFCurrentDirectory(wtif) }, 0);
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFLastDirectory(wtif) }, 1);
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFWriteDirectory(wtif) }, 1);

    // Explicitly create directory 2, populate, and write.
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFCreateDirectory(wtif) }, 0);
    populate_basic_image(wtif, 4, 2, 0x22);
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFWriteDirectory(wtif) }, 1);

    populate_basic_image(wtif, 4, 2, 0x33);
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFWriteDirectory(wtif) }, 1);

    // Navigate back to directory 0, modify a tag, and rewrite in place / relocated.
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFNumberOfDirectories(wtif) }, 3);
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFSetDirectory(wtif, 0) }, 1);
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFLastDirectory(wtif) }, 0);
    {
        // SAFETY: Valid `wtif`.
        let h = unsafe { &*wtif };
        let mut p = h.pipe.borrow_mut();
        p.as_mut()
            .expect("pipe")
            .set_field(TIFFTAG_SUBFILETYPE, TagValue::Long(vec![1]))
            .expect("set subfiletype");
    }
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFRewriteDirectory(wtif) }, 1);
    // SAFETY: Valid `wtif`.
    let dir1_off = unsafe {
        assert_eq!(TIFFSetDirectory(wtif, 1), 1);
        TIFFCurrentDirOffset(wtif)
    };
    assert_ne!(dir1_off, 0);

    // Strile lookup APIs on written strip.
    let mut err_flag: c_int = -1;
    // SAFETY: Valid `wtif` and `err_flag`.
    let off0 = unsafe { TIFFGetStrileOffsetWithErr(wtif, 0, &raw mut err_flag) };
    assert_eq!(err_flag, 0);
    assert_ne!(off0, 0);
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFGetStrileOffset(wtif, 0) }, off0);

    err_flag = -1;
    // SAFETY: Valid `wtif` and `err_flag`.
    let cnt0 = unsafe { TIFFGetStrileByteCountWithErr(wtif, 0, &raw mut err_flag) };
    assert_eq!(err_flag, 0);
    assert_eq!(cnt0, 8);
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFGetStrileByteCount(wtif, 0) }, 8);

    // Out-of-range strile sets `pb_err = 1` cleanly.
    err_flag = 0;
    // SAFETY: Valid `wtif` and `err_flag`.
    assert_eq!(unsafe { TIFFGetStrileOffsetWithErr(wtif, 99, &raw mut err_flag) }, 0);
    assert_eq!(err_flag, 1);
    err_flag = 0;
    assert_eq!(
        // SAFETY: Valid `wtif` and `err_flag`.
        unsafe { TIFFGetStrileByteCountWithErr(wtif, 99, &raw mut err_flag) },
        0
    );
    assert_eq!(err_flag, 1);

    // Jump by offset via `TIFFSetSubDirectory` then unlink directory 2 (`dirn = 2`, 1-based!).
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFSetSubDirectory(wtif, dir1_off) }, 1);
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFUnlinkDirectory(wtif, 2) }, 1);
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFNumberOfDirectories(wtif) }, 2);

    // Close/free writer handle and inspect via reader handle.
    // SAFETY: Valid `wtif`.
    unsafe { TIFFFreeDirectory(wtif) };
    // SAFETY: Reclaim `wtif`.
    drop(unsafe { Box::from_raw(wtif) });

    let rtif = open_shared_handle(buf, "r");
    // SAFETY: Valid `rtif`.
    assert_eq!(unsafe { TIFFNumberOfDirectories(rtif) }, 2);
    // SAFETY: Valid `rtif`.
    assert_eq!(unsafe { TIFFCurrentDirectory(rtif) }, 0);
    // SAFETY: Valid `rtif`.
    assert_eq!(unsafe { TIFFReadDirectory(rtif) }, 1);
    // SAFETY: Valid `rtif`.
    assert_eq!(unsafe { TIFFCurrentDirectory(rtif) }, 1);
    // SAFETY: Past last directory returns 0 cleanly.
    assert_eq!(unsafe { TIFFReadDirectory(rtif) }, 0);
    // Out-of-range SetDirectory returns 0.
    // SAFETY: Valid `rtif`.
    assert_eq!(unsafe { TIFFSetDirectory(rtif, 99) }, 0);
    // SAFETY: Reclaim `rtif`.
    drop(unsafe { Box::from_raw(rtif) });
}

#[test]
fn test_custom_exif_gps_and_deferred_striles() {
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let buf = Arc::new(Mutex::new(Vec::new()));
    let tif = open_shared_handle(Arc::clone(&buf), "w");

    // Create & write EXIF custom IFD, then GPS custom IFD, then link in main IFD.
    // SAFETY: Valid `tif`.
    assert_eq!(unsafe { TIFFCreateEXIFDirectory(tif) }, 0);
    assert_eq!(
        // SAFETY: Valid `tif`.
        unsafe { TIFFCurrentDirectory(tif) },
        TIFF_NON_EXISTENT_DIR_NUMBER
    );
    {
        // SAFETY: Valid `tif`.
        let h = unsafe { &*tif };
        h.pipe
            .borrow_mut()
            .as_mut()
            .expect("pipe")
            .set_field(EXIFTAG_ISOSPEED, TagValue::Long(vec![400]))
            .expect("iso");
    }
    let mut exif_off = 0u64;
    // SAFETY: Valid `tif` and `exif_off`.
    assert_eq!(unsafe { TIFFWriteCustomDirectory(tif, &raw mut exif_off) }, 1);
    assert_ne!(exif_off, 0);

    // SAFETY: Valid `tif`.
    assert_eq!(unsafe { TIFFCreateGPSDirectory(tif) }, 0);
    {
        // SAFETY: Valid `tif`.
        let h = unsafe { &*tif };
        h.pipe
            .borrow_mut()
            .as_mut()
            .expect("pipe")
            .set_field(GPSTAG_VERSIONID, TagValue::Byte(vec![2, 3, 0, 0]))
            .expect("gps ver");
    }
    let mut gps_off = 0u64;
    // SAFETY: Valid `tif` and `gps_off`.
    assert_eq!(unsafe { TIFFWriteCustomDirectory(tif, &raw mut gps_off) }, 1);
    assert_ne!(gps_off, 0);

    // Create custom directory from caller-supplied `CTiffFieldArray` with subfields & custom tag.
    let sub_name = c"SubTag".as_ptr();
    let mut sub_field = CTiffField {
        field_tag: 65011,
        field_readcount: 1,
        field_writecount: 1,
        field_type: 4, // TIFF_LONG
        field_anonymous: 0,
        set_get_field_type: 6, // Uint32
        field_bit: 65,
        field_oktochange: 1,
        field_passcount: 0,
        field_name: sub_name,
        field_subfields: null_mut(),
    };
    let mut sub_arr = CTiffFieldArray {
        array_type: 3,
        allocated_size: 0,
        count: 1,
        fields: &raw mut sub_field,
    };
    let mut custom_field = CTiffField {
        field_tag: 65010,
        field_readcount: 1,
        field_writecount: 1,
        field_type: 4, // TIFF_LONG
        field_anonymous: 0,
        set_get_field_type: 6,
        field_bit: 65,
        field_oktochange: 1,
        field_passcount: 0,
        field_name: null(),
        field_subfields: &raw mut sub_arr,
    };
    let custom_arr = CTiffFieldArray {
        array_type: 3,
        allocated_size: 0,
        count: 1,
        fields: &raw mut custom_field,
    };
    // SAFETY: Valid `tif` and `custom_arr`.
    assert_eq!(unsafe { TIFFCreateCustomDirectory(tif, &raw const custom_arr) }, 0);
    {
        // SAFETY: Valid `tif`.
        let h = unsafe { &*tif };
        h.pipe
            .borrow_mut()
            .as_mut()
            .expect("pipe")
            .set_field(65010, TagValue::Long(vec![777]))
            .expect("custom tag");
    }
    let mut custom_off = 0u64;
    assert_eq!(
        // SAFETY: Valid `tif` and `custom_off`.
        unsafe { TIFFWriteCustomDirectory(tif, &raw mut custom_off) },
        1
    );
    assert_ne!(custom_off, 0);

    // Main IFD with deferred strile arrays + EXIF/GPS pointers.
    // SAFETY: Valid `tif`.
    assert_eq!(unsafe { TIFFCreateDirectory(tif) }, 0);
    // SAFETY: Valid `tif`.
    assert_eq!(unsafe { TIFFDeferStrileArrayWriting(tif) }, 1);
    {
        // SAFETY: Valid `tif`.
        let h = unsafe { &*tif };
        let mut pipe_ref = h.pipe.borrow_mut();
        let pipe = pipe_ref.as_mut().expect("pipe");
        pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![2]))
            .expect("w");
        pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2]))
            .expect("h");
        pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))
            .expect("bps");
        pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]))
            .expect("spp");
        pipe.set_field(TIFFTAG_EXIFIFD, TagValue::Ifd8(vec![exif_off]))
            .expect("exif");
        pipe.set_field(TIFFTAG_GPSIFD, TagValue::Ifd8(vec![gps_off]))
            .expect("gps");
    }
    // SAFETY: Valid `tif`.
    assert_eq!(unsafe { TIFFCheckpointDirectory(tif) }, 1);
    // SAFETY: Valid `tif`.
    assert_eq!(unsafe { TIFFForceStrileArrayWriting(tif) }, 1);
    // SAFETY: Valid `tif`.
    assert_eq!(unsafe { TIFFWriteDirectory(tif) }, 1);
    // SAFETY: Reclaim writer `tif`.
    drop(unsafe { Box::from_raw(tif) });

    // Read EXIF, GPS, and Custom directories back cleanly (`F27`: preserve `TIFFCurrentDirectory == 0`).
    let rtif = open_shared_handle(buf, "r");
    // SAFETY: Valid `rtif`.
    unsafe {
        assert_eq!(TIFFCurrentDirectory(rtif), 0);
        // `F3`/`F28`: `TIFFGetStrile*WithErr` initializes `*pb_err = 1` on OOB without noisy error.
        let mut serr = 0;
        assert_eq!(TIFFGetStrileOffsetWithErr(rtif, 99, &raw mut serr), 0);
        assert_eq!(serr, 1);
        serr = 0;
        assert_eq!(TIFFGetStrileByteCountWithErr(rtif, 99, &raw mut serr), 0);
        assert_eq!(serr, 1);
        assert_eq!(TIFFReadEXIFDirectory(rtif, exif_off), 1);
        assert_eq!(TIFFCurrentDirectory(rtif), 0);
        assert_eq!(TIFFReadGPSDirectory(rtif, gps_off), 1);
        assert_eq!(TIFFCurrentDirectory(rtif), 0);
        assert_eq!(TIFFReadCustomDirectory(rtif, custom_off, &raw const custom_arr), 1);
        assert_eq!(TIFFCurrentDirectory(rtif), 0);
        let h = &*rtif;
        let p = h.pipe.borrow();
        let val = p
            .as_ref()
            .expect("pipe")
            .get_field(65010)
            .and_then(|v| v.as_u32());
        assert_eq!(val, Some(777));
        drop(p);
        // `F28`: `TIFFSetSubDirectory(0)` silently returns `0` and resets `TIFFCurrentDirectory` to `TIFF_NON_EXISTENT_DIR_NUMBER`.
        assert_eq!(TIFFSetSubDirectory(rtif, 0), 0);
        assert_eq!(TIFFCurrentDirectory(rtif), TIFF_NON_EXISTENT_DIR_NUMBER);
    }
    // SAFETY: Reclaim `rtif`.
    drop(unsafe { Box::from_raw(rtif) });
}

#[test]
fn test_write_check_setup_strips_and_error_paths() {
    let _dg = DIAG_HANDLER_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let buf = Arc::new(Mutex::new(Vec::new()));
    let wtif = open_shared_handle(Arc::clone(&buf), "w");

    // Empty IFD lacks ImageWidth -> `TIFFWriteCheck` fails.
    // SAFETY: Valid `wtif` and module.
    assert_eq!(unsafe { TIFFWriteCheck(wtif, 0, c"test_mod".as_ptr()) }, 0);
    // Null module fallback also fails cleanly.
    // SAFETY: Valid `wtif`, null module.
    assert_eq!(unsafe { TIFFWriteCheck(wtif, 0, null()) }, 0);

    // Strip directory setup and checks.
    {
        // SAFETY: Valid `wtif`.
        let h = unsafe { &*wtif };
        let mut p = h.pipe.borrow_mut();
        let pipe = p.as_mut().expect("pipe");
        pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16]))
            .expect("w");
        pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16]))
            .expect("h");
        pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![8]))
            .expect("rps");
    }
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFSetupStrips(wtif) }, 1);
    // Mismatched `tiles = 1` on striped IFD fails.
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFWriteCheck(wtif, 1, c"test_mod".as_ptr()) }, 0);
    // Matching `tiles = 0` succeeds.
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFWriteCheck(wtif, 0, c"test_mod".as_ptr()) }, 1);

    // Zero ImageWidth fails `TIFFWriteCheck` (`scanline_size == 0`).
    {
        // SAFETY: Valid `wtif`.
        let h = unsafe { &*wtif };
        h.pipe
            .borrow_mut()
            .as_mut()
            .expect("pipe")
            .set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![0]))
            .expect("w=0");
    }
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFWriteCheck(wtif, 0, c"test_mod".as_ptr()) }, 0);

    // Tiled directory check including zero tile size.
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFCreateDirectory(wtif) }, 0);
    {
        // SAFETY: Valid `wtif`.
        let h = unsafe { &*wtif };
        let mut p = h.pipe.borrow_mut();
        let pipe = p.as_mut().expect("pipe");
        pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32]))
            .expect("w");
        pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![32]))
            .expect("h");
        pipe.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16]))
            .expect("tw");
        pipe.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16]))
            .expect("tl");
    }
    // Scanline write check on tiled IFD fails; tile write check succeeds.
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFWriteCheck(wtif, 0, c"test_mod".as_ptr()) }, 0);
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFWriteCheck(wtif, 1, c"test_mod".as_ptr()) }, 1);
    // Zero BitsPerSample on valid tiled dimensions passes `setup_strips` and fails `tile_size64`.
    {
        // SAFETY: Valid `wtif`.
        let h = unsafe { &*wtif };
        let mut p = h.pipe.borrow_mut();
        let pipe = p.as_mut().expect("pipe");
        pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![0]))
            .expect("bps=0");
    }
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFWriteCheck(wtif, 1, c"test_mod".as_ptr()) }, 0);
    {
        // SAFETY: Valid `wtif`.
        let h = unsafe { &*wtif };
        h.pipe
            .borrow_mut()
            .as_mut()
            .expect("pipe")
            .set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![0]))
            .expect("tw=0");
    }
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFWriteCheck(wtif, 1, c"test_mod".as_ptr()) }, 0);

    // Populate a valid strip so reader can open.
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFCreateDirectory(wtif) }, 0);
    populate_basic_image(wtif, 4, 2, 0x55);
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFWriteDirectory(wtif) }, 1);

    // Error paths on `wtif`: empty/invalid custom field arrays, null output pointer, invalid unlink.
    let empty_arr = CTiffFieldArray {
        array_type: 3,
        allocated_size: 0,
        count: 0,
        fields: null_mut(),
    };
    // SAFETY: Valid `wtif` and empty array.
    assert_eq!(unsafe { TIFFCreateCustomDirectory(wtif, &raw const empty_arr) }, 0);
    // SAFETY: Valid `wtif`.
    assert_eq!(unsafe { TIFFCreateDirectory(wtif) }, 0);

    let bad_null_fields = CTiffFieldArray {
        array_type: 3,
        allocated_size: 0,
        count: 1,
        fields: null_mut(),
    };
    let mut bad_type_field = CTiffField {
        field_tag: 65020,
        field_readcount: 1,
        field_writecount: 1,
        field_type: 9999,
        field_anonymous: 1,
        set_get_field_type: -5,
        field_bit: 65,
        field_oktochange: 1,
        field_passcount: 0,
        field_name: null(),
        field_subfields: null_mut(),
    };
    let bad_type_arr = CTiffFieldArray {
        array_type: 3,
        allocated_size: 0,
        count: 1,
        fields: &raw mut bad_type_field,
    };
    let mut neg_type_field = bad_type_field;
    neg_type_field.field_type = -1;
    let neg_type_arr = CTiffFieldArray {
        array_type: 3,
        allocated_size: 0,
        count: 1,
        fields: &raw mut neg_type_field,
    };
    let mut bad_sub_parent = bad_type_field;
    bad_sub_parent.field_type = 4; // TIFF_LONG
    bad_sub_parent.field_subfields = (&raw const bad_null_fields).cast_mut();
    let bad_sub_arr = CTiffFieldArray {
        array_type: 3,
        allocated_size: 0,
        count: 1,
        fields: &raw mut bad_sub_parent,
    };
    // SAFETY: Error verification checks.
    unsafe {
        assert_eq!(TIFFCreateCustomDirectory(wtif, null()), -1);
        assert_eq!(TIFFCreateCustomDirectory(wtif, &raw const bad_null_fields), -1);
        assert_eq!(TIFFCreateCustomDirectory(wtif, &raw const bad_type_arr), -1);
        assert_eq!(TIFFCreateCustomDirectory(wtif, &raw const neg_type_arr), -1);
        assert_eq!(TIFFCreateCustomDirectory(wtif, &raw const bad_sub_arr), -1);
        assert_eq!(TIFFReadCustomDirectory(wtif, 0, null()), 0);
        assert_eq!(TIFFReadCustomDirectory(wtif, 999_999, &raw const empty_arr), 0);
        assert_eq!(TIFFReadEXIFDirectory(wtif, 999_999), 0);
        assert_eq!(TIFFReadGPSDirectory(wtif, 999_999), 0);
        assert_eq!(TIFFWriteCustomDirectory(wtif, null_mut()), 0);
        let mut custom_tmp = 0u64;
        assert_eq!(TIFFWriteCustomDirectory(wtif, &raw mut custom_tmp), 0);
        assert_eq!(TIFFUnlinkDirectory(wtif, 0), 0);
        assert_eq!(TIFFSetSubDirectory(wtif, 999_999), 0);
        assert_eq!(TIFFSetDirectory(wtif, 999_999), 0);
    }

    // Read-only errors (`TIFFWriteCheck`, `TIFFSetupStrips`, `TIFFDeferStrileArrayWriting`, etc.)
    let rtif = open_shared_handle(buf, "r");
    // SAFETY: Valid `rtif`.
    unsafe {
        assert_eq!(TIFFWriteCheck(rtif, 0, c"test_mod".as_ptr()), 0);
        assert_eq!(TIFFWriteDirectory(rtif), 1);
        assert_eq!(TIFFCheckpointDirectory(rtif), 1);
        assert_eq!(TIFFRewriteDirectory(rtif), 0);
        assert_eq!(TIFFDeferStrileArrayWriting(rtif), 0);
        assert_eq!(TIFFForceStrileArrayWriting(rtif), 0);
        assert_eq!(TIFFReadDirectory(rtif), 0);
    }
    // SAFETY: Reclaim `rtif`.
    drop(unsafe { Box::from_raw(rtif) });

    // Corrupt next_ifd / max_dir_count errors on live handles exercise Err paths.
    let err_buf = Arc::new(Mutex::new(Vec::new()));
    let etif = open_shared_handle(Arc::clone(&err_buf), "w");
    {
        // SAFETY: Valid `etif`.
        let h = unsafe { &*etif };
        h.pipe
            .borrow_mut()
            .as_mut()
            .expect("pipe")
            .doc_mut()
            .expect("doc")
            .set_max_dir_count(0);
    }
    populate_basic_image(etif, 2, 2, 0x10);
    // Exceeding `max_dir_count == 0` fails `TIFFNumberOfDirectories` and `TIFFWriteDirectory`.
    // SAFETY: Valid `etif`.
    unsafe {
        assert_eq!(TIFFWriteDirectory(etif), 0);
        assert_eq!(TIFFNumberOfDirectories(etif), 0);
    }
    // SAFETY: Reclaim `etif`.
    drop(unsafe { Box::from_raw(etif) });

    // Truncated next-IFD pointer fails `TIFFReadDirectory` and `TIFFSetDirectory`.
    let chain_buf = Arc::new(Mutex::new(Vec::new()));
    let c_wtif = open_shared_handle(Arc::clone(&chain_buf), "w");
    populate_basic_image(c_wtif, 2, 2, 0x10);
    // SAFETY: Valid `c_wtif`.
    assert_eq!(unsafe { TIFFCheckpointDirectory(c_wtif) }, 1);
    // SAFETY: Valid `c_wtif`.
    let ifd0_off = unsafe { TIFFCurrentDirOffset(c_wtif) } as usize;
    // SAFETY: Valid `c_wtif`.
    assert_eq!(unsafe { TIFFWriteDirectory(c_wtif) }, 1);
    // SAFETY: Reclaim `c_wtif`.
    drop(unsafe { Box::from_raw(c_wtif) });
    {
        let mut bytes = chain_buf.lock().expect("lock");
        let n_entries = u16::from_le_bytes([bytes[ifd0_off], bytes[ifd0_off + 1]]) as usize;
        let next_off_pos = ifd0_off + 2 + n_entries * 12;
        bytes[next_off_pos..next_off_pos + 4].copy_from_slice(&999_999u32.to_le_bytes());
    }
    let bad_rtif = open_shared_handle(chain_buf, "r");
    // SAFETY: Valid `bad_rtif`.
    unsafe {
        assert_eq!(TIFFReadDirectory(bad_rtif), 0);
        assert_eq!(TIFFSetDirectory(bad_rtif, 1), 0);
        (*bad_rtif)
            .pipe
            .borrow_mut()
            .as_mut()
            .expect("pipe")
            .doc_mut()
            .expect("doc")
            .set_max_dir_count(0);
        assert_eq!(TIFFNumberOfDirectories(bad_rtif), 0);
    }
    // SAFETY: Reclaim `bad_rtif`.
    drop(unsafe { Box::from_raw(bad_rtif) });

    // Failed `TIFFCreateDirectory` via failing dirty-scanline flush.
    let fail_cnt = Arc::new(AtomicUsize::new(0));
    struct FailOnFlushIo {
        data: Vec<u8>,
        pos: u64,
        fail_after: Arc<AtomicUsize>,
    }
    impl ClientIoOps for FailOnFlushIo {
        fn read(&mut self, buf: &mut [u8]) -> TiffResult<usize> {
            let start = self.pos as usize;
            if start >= self.data.len() {
                return Ok(0);
            }
            let n = (self.data.len() - start).min(buf.len());
            buf[..n].copy_from_slice(&self.data[start..start + n]);
            self.pos += n as u64;
            Ok(n)
        }
        fn write(&mut self, buf: &[u8]) -> TiffResult<usize> {
            if self.fail_after.load(std::sync::atomic::Ordering::SeqCst) > 0 {
                return Err(TiffError::Io {
                    kind: std::io::ErrorKind::Other,
                    message: "injected flush error".into(),
                });
            }
            let start = self.pos as usize;
            if start + buf.len() > self.data.len() {
                self.data.resize(start + buf.len(), 0);
            }
            self.data[start..start + buf.len()].copy_from_slice(buf);
            self.pos += buf.len() as u64;
            Ok(buf.len())
        }
        fn seek(&mut self, offset: u64, origin: SeekOrigin) -> TiffResult<u64> {
            let base: i128 = match origin {
                SeekOrigin::Start => 0,
                SeekOrigin::Current => self.pos as i128,
                SeekOrigin::End => self.data.len() as i128,
            };
            self.pos = (base + i128::from(offset as i64)).max(0) as u64;
            Ok(self.pos)
        }
        fn size(&mut self) -> TiffResult<u64> {
            Ok(self.data.len() as u64)
        }
        fn close(&mut self) -> TiffResult<()> {
            Ok(())
        }
    }
    let fio = ClientCallbackIo::new(
        Box::new(FailOnFlushIo {
            data: Vec::new(),
            pos: 0,
            fail_after: Arc::clone(&fail_cnt),
        }),
        "fail_io",
    );
    let cd = Arc::new(AtomicUsize::new(0));
    let sl = Arc::new(AtomicUsize::new(0));
    let fdoc = TiffDocument::open_client(
        fio,
        "w",
        OpenOptions::default(),
        Arc::new(CapiDiagnosticHandler::new(
            Arc::clone(&sl),
            Arc::clone(&cd),
            HandleOpenOpts::default(),
        )),
        Some(CodecRegistry::default_registry().as_factory()),
        0,
        None,
    )
    .expect("open fail doc");
    let fpipe = TiffPipeline::from_document(fdoc, CodecRegistry::default_registry().clone());
    let ftif = Box::into_raw(Box::new(TiffHandle::new(
        "fail_io",
        2,
        -1,
        cd,
        sl,
        ClientProcs::default(),
        HandleOpenOpts::default(),
        Some(fpipe),
    )));
    // SAFETY: `ftif` just allocated.
    unsafe { (*ftif).bind_self_ptr(ftif) };
    {
        // SAFETY: Valid `ftif`.
        let h = unsafe { &*ftif };
        let mut p = h.pipe.borrow_mut();
        let pipe = p.as_mut().expect("pipe");
        pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![2]))
            .expect("w");
        pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2]))
            .expect("h");
        pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))
            .expect("bps");
        pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]))
            .expect("spp");
        pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2]))
            .expect("rps");
        pipe.write_scanline(0, 0, &[1u8, 2]).expect("scanline");
    }
    fail_cnt.store(1, std::sync::atomic::Ordering::SeqCst);
    // Dirty scanline flush fails when switching/creating directory!
    // SAFETY: Valid `ftif`.
    assert_eq!(unsafe { TIFFCreateDirectory(ftif) }, -1);
    // SAFETY: Reclaim `ftif`.
    drop(unsafe { Box::from_raw(ftif) });

    // Re-entrant borrow guard coverage on directory operations while `pipe` is borrowed.
    {
        // SAFETY: `wtif` has a live `TiffHandle`.
        let _held = unsafe { &*wtif }.pipe.borrow_mut();
        // SAFETY: Intentional re-entrancy checks verify safe fallback/error handling.
        unsafe {
            TIFFFreeDirectory(wtif);
            assert_eq!(TIFFLastDirectory(wtif), 0);
            assert_eq!(TIFFSetSubDirectory(wtif, 0), 0);
            assert_eq!(TIFFNumberOfDirectories(wtif), 0);
            assert_eq!(TIFFWriteDirectory(wtif), 0);
        }
    }

    // Cleared pipeline (`pipe = None`) returns safe defaults on every dir_ffi symbol.
    {
        // SAFETY: Valid `wtif`.
        *unsafe { (*wtif).pipe.borrow_mut() } = None;
    }
    let mut err_flag: c_int = 0;
    let mut off_out: u64 = 0;
    // SAFETY: Testing missing-pipeline and null-handle paths.
    unsafe {
        for ptr in [wtif, null_mut()] {
            assert_eq!(TIFFReadDirectory(ptr), 0);
            assert_eq!(TIFFReadCustomDirectory(ptr, 0, &raw const empty_arr), 0);
            assert_eq!(TIFFReadEXIFDirectory(ptr, 0), 0);
            assert_eq!(TIFFReadGPSDirectory(ptr, 0), 0);
            assert_eq!(TIFFCreateDirectory(ptr), -1);
            assert_eq!(TIFFCreateCustomDirectory(ptr, &raw const empty_arr), -1);
            assert_eq!(TIFFCreateEXIFDirectory(ptr), -1);
            assert_eq!(TIFFCreateGPSDirectory(ptr), -1);
            TIFFFreeDirectory(ptr);
            assert_eq!(TIFFLastDirectory(ptr), 0);
            assert_eq!(TIFFSetDirectory(ptr, 0), 0);
            assert_eq!(TIFFSetSubDirectory(ptr, 0), 0);
            assert_eq!(TIFFUnlinkDirectory(ptr, 1), 0);
            assert_eq!(TIFFWriteDirectory(ptr), 0);
            assert_eq!(TIFFWriteCustomDirectory(ptr, &raw mut off_out), 0);
            assert_eq!(TIFFCheckpointDirectory(ptr), 0);
            assert_eq!(TIFFRewriteDirectory(ptr), 0);
            assert_eq!(TIFFCurrentDirectory(ptr), TIFF_NON_EXISTENT_DIR_NUMBER);
            assert_eq!(TIFFNumberOfDirectories(ptr), 0);
            assert_eq!(TIFFCurrentDirOffset(ptr), 0);
            assert_eq!(TIFFDeferStrileArrayWriting(ptr), 0);
            assert_eq!(TIFFForceStrileArrayWriting(ptr), 0);
            assert_eq!(TIFFGetStrileOffset(ptr, 0), 0);
            assert_eq!(TIFFGetStrileOffsetWithErr(ptr, 0, &raw mut err_flag), 0);
            assert_eq!(err_flag, 1);
            assert_eq!(TIFFGetStrileByteCount(ptr, 0), 0);
            assert_eq!(TIFFGetStrileByteCountWithErr(ptr, 0, &raw mut err_flag), 0);
            assert_eq!(err_flag, 1);
            assert_eq!(TIFFSetupStrips(ptr), 0);
            assert_eq!(TIFFWriteCheck(ptr, 0, null()), 0);
        }
    }
    // SAFETY: Reclaim `wtif`.
    drop(unsafe { Box::from_raw(wtif) });
}
