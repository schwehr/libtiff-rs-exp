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

//! Shared C ABI layout definitions, opaque [`TiffHandle`] (`TIFF`), arena/cache helpers,
//! client I/O and diagnostic adapters, and `catch_unwind` FFI guards for `tiff-capi`.

use std::cell::{Cell, RefCell, UnsafeCell};
use std::collections::BTreeMap;
use std::ffi::{c_char, c_int, c_long, c_uchar, c_ushort, c_void, CStr, CString};
use std::io;
use std::mem::{align_of, offset_of, size_of};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
use std::sync::Arc;

use tiff_core::alloc::OpenOptions;
use tiff_core::color::{CieLabToRgb, TiffDisplay};
use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::tags::TiffDataType;
use tiff_io::directory::{DocTagExtender, TiffDocument};
use tiff_io::field::{FieldDescriptor, FieldInfo, FieldRegistry};
use tiff_io::stream::{ClientIoOps, DiagnosticHandler, SeekOrigin};
use tiff_codecs::TiffPipeline;

#[cfg(test)]
#[path = "handle_tests.rs"]
mod handle_tests;

/// Opaque client stream handle (`thandle_t`).
pub type ThandleT = *mut c_void;
/// Signed byte-count type matching C `tmsize_t` (`ptrdiff_t` / `ssize_t`).
pub type TmsizeT = isize;
/// Unsigned 64-bit stream offset type matching C `toff_t` (`uint64_t`).
pub type ToffT = u64;

/// C `TIFFReadWriteProc` callback signature.
pub type TIFFReadWriteProc =
    Option<unsafe extern "C-unwind" fn(ThandleT, *mut c_void, TmsizeT) -> TmsizeT>;
/// C `TIFFSeekProc` callback signature.
pub type TIFFSeekProc = Option<unsafe extern "C-unwind" fn(ThandleT, ToffT, c_int) -> ToffT>;
/// C `TIFFCloseProc` callback signature.
pub type TIFFCloseProc = Option<unsafe extern "C-unwind" fn(ThandleT) -> c_int>;
/// C `TIFFSizeProc` callback signature.
pub type TIFFSizeProc = Option<unsafe extern "C-unwind" fn(ThandleT) -> ToffT>;
/// C `TIFFMapFileProc` callback signature.
pub type TIFFMapFileProc =
    Option<unsafe extern "C-unwind" fn(ThandleT, *mut *mut c_void, *mut ToffT) -> c_int>;
/// C `TIFFUnmapFileProc` callback signature.
pub type TIFFUnmapFileProc = Option<unsafe extern "C-unwind" fn(ThandleT, *mut c_void, ToffT)>;
/// C `TIFFExtendProc` callback signature.
pub type TIFFExtendProc = Option<unsafe extern "C-unwind" fn(*mut TiffHandle)>;

/// C `TIFFErrorHandler` callback signature (opaque `va_list` pointer forwarded from C).
pub type TIFFErrorHandler =
    Option<unsafe extern "C-unwind" fn(*const c_char, *const c_char, *mut c_void)>;
/// C `TIFFErrorHandlerExt` callback signature.
pub type TIFFErrorHandlerExt =
    Option<unsafe extern "C-unwind" fn(ThandleT, *const c_char, *const c_char, *mut c_void)>;
/// C `TIFFErrorHandlerExtR` callback signature.
pub type TIFFErrorHandlerExtR = Option<
    unsafe extern "C-unwind" fn(
        *mut TiffHandle,
        *mut c_void,
        *const c_char,
        *const c_char,
        *mut c_void,
    ) -> c_int,
>;

/// C `TIFFVSetMethod` callback signature.
pub type TIFFVSetMethod =
    Option<unsafe extern "C-unwind" fn(*mut TiffHandle, u32, *mut c_void) -> c_int>;
/// C `TIFFVGetMethod` callback signature.
pub type TIFFVGetMethod =
    Option<unsafe extern "C-unwind" fn(*mut TiffHandle, u32, *mut c_void) -> c_int>;
/// C `TIFFPrintMethod` callback signature (`FILE *` represented opaquely).
pub type TIFFPrintMethod =
    Option<unsafe extern "C-unwind" fn(*mut TiffHandle, *mut c_void, c_long)>;
/// C `TIFFInitMethod` codec initialization callback signature.
pub type TIFFInitMethod = Option<unsafe extern "C-unwind" fn(*mut TiffHandle, c_int) -> c_int>;

/// C `tileContigRoutine` RGBA put callback signature.
pub type TileContigRoutine = Option<
    unsafe extern "C-unwind" fn(
        *mut CTiffRgbaImage,
        *mut u32,
        u32,
        u32,
        u32,
        u32,
        i32,
        i32,
        *mut u8,
    ),
>;
/// C `tileSeparateRoutine` RGBA put callback signature.
pub type TileSeparateRoutine = Option<
    unsafe extern "C-unwind" fn(
        *mut CTiffRgbaImage,
        *mut u32,
        u32,
        u32,
        u32,
        u32,
        i32,
        i32,
        *mut u8,
        *mut u8,
        *mut u8,
        *mut u8,
    ),
>;
/// C `TIFFRGBAImage::get` callback signature.
pub type RgbaGetRoutine =
    Option<unsafe extern "C-unwind" fn(*mut CTiffRgbaImage, *mut u32, u32, u32) -> c_int>;

/// Display characteristics struct (`TIFFDisplay`).
pub type CTiffDisplay = TiffDisplay;
/// CIE L*a*b* to RGB conversion tables (`TIFFCIELabToRGB`).
pub type CTiffCieLabToRgb = CieLabToRgb;

/// YCbCr-to-RGB conversion lookup-table pointers (`TIFFYCbCrToRGB`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CTiffYCbCrToRgb {
    /// Clamped range table pointer shifted by `+256`.
    pub clamptab: *mut u8,
    /// Cr -> R lookup table pointer (`256` entries).
    pub cr_r_tab: *mut c_int,
    /// Cb -> B lookup table pointer (`256` entries).
    pub cb_b_tab: *mut c_int,
    /// Cr -> G fixed-point lookup table pointer (`256` entries).
    pub cr_g_tab: *mut i32,
    /// Cb -> G fixed-point lookup table pointer (`256` entries).
    pub cb_g_tab: *mut i32,
    /// Y luminance lookup table pointer (`256` entries).
    pub y_tab: *mut i32,
}

/// Union `TIFFRGBAImage::put`.
#[repr(C)]
#[derive(Clone, Copy)]
pub union CTiffRgbaPutUnion {
    /// Generic opaque put pointer.
    pub any: Option<unsafe extern "C-unwind" fn(*mut CTiffRgbaImage)>,
    /// Packed/contiguous strip/tile put routine.
    pub contig: TileContigRoutine,
    /// Separate-plane strip/tile put routine.
    pub separate: TileSeparateRoutine,
}

/// Public C ABI RGBA image reader state (`TIFFRGBAImage`).
#[repr(C)]
pub struct CTiffRgbaImage {
    /// Underlying TIFF handle.
    pub tif: *mut TiffHandle,
    /// Non-zero to abort immediately on decode errors.
    pub stoponerr: c_int,
    /// Non-zero when planar config is contiguous.
    pub is_contig: c_int,
    /// Alpha type constant (`EXTRASAMPLE_*`).
    pub alpha: c_int,
    /// Image width in pixels.
    pub width: u32,
    /// Image length in pixels.
    pub height: u32,
    /// Bits per sample.
    pub bitspersample: u16,
    /// Samples per pixel.
    pub samplesperpixel: u16,
    /// Source orientation tag value.
    pub orientation: u16,
    /// Requested target orientation tag value.
    pub req_orientation: u16,
    /// Photometric interpretation tag value.
    pub photometric: u16,
    /// Red palette colormap pointer.
    pub redcmap: *mut u16,
    /// Green palette colormap pointer.
    pub greencmap: *mut u16,
    /// Blue palette colormap pointer.
    pub bluecmap: *mut u16,
    /// Image read-and-convert entry routine.
    pub get: RgbaGetRoutine,
    /// Strip/tile pixel packing callback union.
    pub put: CTiffRgbaPutUnion,
    /// Optional sample remapping LUT.
    pub map: *mut u8,
    /// Optional bilevel 1-to-8 lookup table.
    pub bwmap: *mut *mut u32,
    /// Optional palette lookup table.
    pub palmap: *mut *mut u32,
    /// Optional YCbCr conversion table block.
    pub ycbcr: *mut CTiffYCbCrToRgb,
    /// Optional CIE Lab conversion table block.
    pub cielab: *mut CTiffCieLabToRgb,
    /// Optional unassociated-to-associated alpha LUT.
    pub ua_to_aa: *mut u8,
    /// Optional 16-to-8 sample scaling LUT.
    pub bitdepth16_to_8: *mut u8,
    /// Row offset adjustment (`-width`, `0`, etc.).
    pub row_offset: c_int,
    /// Column offset adjustment.
    pub col_offset: c_int,
}

/// Registered compression codec entry (`TIFFCodec`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CTiffCodec {
    /// Human-readable codec name.
    pub name: *const c_char,
    /// TIFF compression tag scheme (`COMPRESSION_*`).
    pub scheme: u16,
    /// Codec init callback pointer.
    pub init: TIFFInitMethod,
}

/// Tag method dispatch table (`TIFFTagMethods`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CTiffTagMethods {
    /// Tag setter callback.
    pub vsetfield: TIFFVSetMethod,
    /// Tag getter callback.
    pub vgetfield: TIFFVGetMethod,
    /// Directory printer callback.
    pub printdir: TIFFPrintMethod,
}

#[allow(improper_ctypes)]
extern "C-unwind" {
    fn libtiff_rs_default_vsetfield(tif: *mut TiffHandle, tag: u32, ap: *mut c_void) -> c_int;
    fn libtiff_rs_default_vgetfield(tif: *mut TiffHandle, tag: u32, ap: *mut c_void) -> c_int;
    fn libtiff_rs_dispatch_diag(
        is_error: c_int,
        tif: *mut TiffHandle,
        clientdata: ThandleT,
        ext_handler: TIFFErrorHandlerExtR,
        ext_user_data: *mut c_void,
        module: *const c_char,
        fmt: *const c_char,
        argc: u32,
        kinds: *const u32,
        ivals: *const u64,
        dvals: *const f64,
        svals: *const *const c_char,
    );
}

impl Default for CTiffTagMethods {
    fn default() -> Self {
        Self {
            vsetfield: Some(libtiff_rs_default_vsetfield),
            vgetfield: Some(libtiff_rs_default_vgetfield),
            printdir: None,
        }
    }
}

/// Legacy caller-extensible field descriptor (`TIFFFieldInfo`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CTiffFieldInfo {
    /// Numeric tag identifier.
    pub field_tag: u32,
    /// Expected element count on read (`TIFF_VARIABLE`, `TIFF_SPP`, etc.).
    pub field_readcount: i16,
    /// Expected element count on write.
    pub field_writecount: i16,
    /// Canonical `TIFFDataType`.
    pub field_type: c_int,
    /// Field presence bit (`FIELD_*`).
    pub field_bit: c_ushort,
    /// Whether modifiable while writing.
    pub field_oktochange: c_uchar,
    /// Whether `TIFFSetField`/`TIFFGetField` passes explicit count.
    pub field_passcount: c_uchar,
    /// NUL-terminated ASCII field name.
    pub field_name: *const c_char,
}

impl CTiffFieldInfo {
    /// Converts a C `TIFFFieldInfo` entry into an internal [`FieldInfo`].
    ///
    /// # Safety
    ///
    /// `self.field_name`, if non-null, must point to a valid NUL-terminated C string.
    pub unsafe fn to_field_info(&self) -> TiffResult<FieldInfo> {
        let raw_type = u16::try_from(self.field_type).map_err(|_| {
            TiffError::invalid_argument(
                "TIFFMergeFieldInfo",
                "Invalid TIFFDataType in TIFFFieldInfo in %s",
            )
        })?;
        let Some(field_type) = TiffDataType::from_u16(raw_type) else {
            return Err(TiffError::invalid_argument(
                "TIFFMergeFieldInfo",
                "Unknown TIFFDataType in TIFFFieldInfo in %s",
            ));
        };
        let name = if self.field_name.is_null() {
            format!("Tag {}", self.field_tag)
        } else {
            // SAFETY: Caller guarantees `field_name` is non-null and NUL-terminated.
            let cstr = unsafe { CStr::from_ptr(self.field_name) };
            cstr.to_string_lossy().into_owned()
        };
        Ok(FieldInfo {
            tag: self.field_tag,
            read_count: self.field_readcount,
            write_count: self.field_writecount,
            field_type,
            field_bit: self.field_bit,
            ok_to_change: self.field_oktochange != 0,
            pass_count: self.field_passcount != 0,
            name,
        })
    }
}

/// Full field metadata descriptor (`TIFFField`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CTiffField {
    /// Numeric tag identifier.
    pub field_tag: u32,
    /// Expected element count on read.
    pub field_readcount: i16,
    /// Expected element count on write.
    pub field_writecount: i16,
    /// Canonical `TIFFDataType`.
    pub field_type: c_int,
    /// Non-zero when synthesized anonymously.
    pub field_anonymous: u32,
    /// Varargs set/get type convention (`TIFFSetGetFieldType`).
    pub set_get_field_type: c_int,
    /// Field presence bit (`FIELD_*`).
    pub field_bit: c_ushort,
    /// Whether modifiable while writing.
    pub field_oktochange: c_uchar,
    /// Whether varargs passes explicit count.
    pub field_passcount: c_uchar,
    /// NUL-terminated ASCII field name.
    pub field_name: *const c_char,
    /// Child sub-IFD field table, or null.
    pub field_subfields: *mut CTiffFieldArray,
}

/// Array of [`CTiffField`] descriptors (`TIFFFieldArray`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CTiffFieldArray {
    /// Array category (`TIFFFieldArrayType`: `0=Image`, `1=Exif`, `2=Gps`, `3=Other`).
    pub array_type: c_int,
    /// Allocated capacity (`0` for static arrays).
    pub allocated_size: u32,
    /// Number of valid field descriptors in `fields`.
    pub count: u32,
    /// Pointer to `count` contiguous `TIFFField` entries.
    pub fields: *mut CTiffField,
}

/// Open-time configuration struct (`TIFFOpenOptions`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CTiffOpenOptions {
    /// Optional per-handle error callback.
    pub errorhandler: TIFFErrorHandlerExtR,
    /// Opaque user context forwarded to `errorhandler`.
    pub errorhandler_user_data: *mut c_void,
    /// Optional per-handle warning callback.
    pub warnhandler: TIFFErrorHandlerExtR,
    /// Opaque user context forwarded to `warnhandler`.
    pub warnhandler_user_data: *mut c_void,
    /// Maximum bytes for a single allocation (`0` = unlimited).
    pub max_single_mem_alloc: TmsizeT,
    /// Maximum cumulated bytes across the handle (`0` = unlimited).
    pub max_cumulated_mem_alloc: TmsizeT,
    /// Non-zero to emit warnings on unknown tags.
    pub warn_about_unknown_tags: c_int,
}

impl Default for CTiffOpenOptions {
    fn default() -> Self {
        Self {
            errorhandler: None,
            errorhandler_user_data: null_mut(),
            warnhandler: None,
            warnhandler_user_data: null_mut(),
            max_single_mem_alloc: 0,
            max_cumulated_mem_alloc: 0,
            warn_about_unknown_tags: 0,
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<CTiffDisplay>() == 84);
    assert!(align_of::<CTiffDisplay>() == 4);
    assert!(offset_of!(CTiffDisplay, d_mat) == 0);
    assert!(offset_of!(CTiffDisplay, d_ycr) == 36);
    assert!(offset_of!(CTiffDisplay, d_ycg) == 40);
    assert!(offset_of!(CTiffDisplay, d_ycb) == 44);
    assert!(offset_of!(CTiffDisplay, d_vrwr) == 48);
    assert!(offset_of!(CTiffDisplay, d_vrwg) == 52);
    assert!(offset_of!(CTiffDisplay, d_vrwb) == 56);
    assert!(offset_of!(CTiffDisplay, d_y0r) == 60);
    assert!(offset_of!(CTiffDisplay, d_y0g) == 64);
    assert!(offset_of!(CTiffDisplay, d_y0b) == 68);
    assert!(offset_of!(CTiffDisplay, d_gamma_r) == 72);
    assert!(offset_of!(CTiffDisplay, d_gamma_g) == 76);
    assert!(offset_of!(CTiffDisplay, d_gamma_b) == 80);

    assert!(size_of::<CTiffCieLabToRgb>() == 18124);
    assert!(align_of::<CTiffCieLabToRgb>() == 4);
    assert!(offset_of!(CTiffCieLabToRgb, range) == 0);
    assert!(offset_of!(CTiffCieLabToRgb, rstep) == 4);
    assert!(offset_of!(CTiffCieLabToRgb, gstep) == 8);
    assert!(offset_of!(CTiffCieLabToRgb, bstep) == 12);
    assert!(offset_of!(CTiffCieLabToRgb, x0) == 16);
    assert!(offset_of!(CTiffCieLabToRgb, y0) == 20);
    assert!(offset_of!(CTiffCieLabToRgb, z0) == 24);
    assert!(offset_of!(CTiffCieLabToRgb, display) == 28);
    assert!(offset_of!(CTiffCieLabToRgb, yr2r) == 112);
    assert!(offset_of!(CTiffCieLabToRgb, yg2g) == 6116);
    assert!(offset_of!(CTiffCieLabToRgb, yb2b) == 12120);

    assert!(size_of::<CTiffYCbCrToRgb>() == 48);
    assert!(align_of::<CTiffYCbCrToRgb>() == 8);
    assert!(offset_of!(CTiffYCbCrToRgb, clamptab) == 0);
    assert!(offset_of!(CTiffYCbCrToRgb, cr_r_tab) == 8);
    assert!(offset_of!(CTiffYCbCrToRgb, cb_b_tab) == 16);
    assert!(offset_of!(CTiffYCbCrToRgb, cr_g_tab) == 24);
    assert!(offset_of!(CTiffYCbCrToRgb, cb_g_tab) == 32);
    assert!(offset_of!(CTiffYCbCrToRgb, y_tab) == 40);

    assert!(size_of::<CTiffRgbaPutUnion>() == 8);
    assert!(offset_of!(CTiffRgbaPutUnion, any) == 0);
    assert!(offset_of!(CTiffRgbaPutUnion, contig) == 0);
    assert!(offset_of!(CTiffRgbaPutUnion, separate) == 0);

    assert!(size_of::<CTiffRgbaImage>() == 144);
    assert!(align_of::<CTiffRgbaImage>() == 8);
    assert!(offset_of!(CTiffRgbaImage, tif) == 0);
    assert!(offset_of!(CTiffRgbaImage, stoponerr) == 8);
    assert!(offset_of!(CTiffRgbaImage, is_contig) == 12);
    assert!(offset_of!(CTiffRgbaImage, alpha) == 16);
    assert!(offset_of!(CTiffRgbaImage, width) == 20);
    assert!(offset_of!(CTiffRgbaImage, height) == 24);
    assert!(offset_of!(CTiffRgbaImage, bitspersample) == 28);
    assert!(offset_of!(CTiffRgbaImage, samplesperpixel) == 30);
    assert!(offset_of!(CTiffRgbaImage, orientation) == 32);
    assert!(offset_of!(CTiffRgbaImage, req_orientation) == 34);
    assert!(offset_of!(CTiffRgbaImage, photometric) == 36);
    assert!(offset_of!(CTiffRgbaImage, redcmap) == 40);
    assert!(offset_of!(CTiffRgbaImage, greencmap) == 48);
    assert!(offset_of!(CTiffRgbaImage, bluecmap) == 56);
    assert!(offset_of!(CTiffRgbaImage, get) == 64);
    assert!(offset_of!(CTiffRgbaImage, put) == 72);
    assert!(offset_of!(CTiffRgbaImage, map) == 80);
    assert!(offset_of!(CTiffRgbaImage, bwmap) == 88);
    assert!(offset_of!(CTiffRgbaImage, palmap) == 96);
    assert!(offset_of!(CTiffRgbaImage, ycbcr) == 104);
    assert!(offset_of!(CTiffRgbaImage, cielab) == 112);
    assert!(offset_of!(CTiffRgbaImage, ua_to_aa) == 120);
    assert!(offset_of!(CTiffRgbaImage, bitdepth16_to_8) == 128);
    assert!(offset_of!(CTiffRgbaImage, row_offset) == 136);
    assert!(offset_of!(CTiffRgbaImage, col_offset) == 140);

    assert!(size_of::<CTiffCodec>() == 24);
    assert!(align_of::<CTiffCodec>() == 8);
    assert!(offset_of!(CTiffCodec, name) == 0);
    assert!(offset_of!(CTiffCodec, scheme) == 8);
    assert!(offset_of!(CTiffCodec, init) == 16);

    assert!(size_of::<CTiffTagMethods>() == 24);
    assert!(align_of::<CTiffTagMethods>() == 8);
    assert!(offset_of!(CTiffTagMethods, vsetfield) == 0);
    assert!(offset_of!(CTiffTagMethods, vgetfield) == 8);
    assert!(offset_of!(CTiffTagMethods, printdir) == 16);

    assert!(size_of::<CTiffFieldInfo>() == 24);
    assert!(align_of::<CTiffFieldInfo>() == 8);
    assert!(offset_of!(CTiffFieldInfo, field_tag) == 0);
    assert!(offset_of!(CTiffFieldInfo, field_readcount) == 4);
    assert!(offset_of!(CTiffFieldInfo, field_writecount) == 6);
    assert!(offset_of!(CTiffFieldInfo, field_type) == 8);
    assert!(offset_of!(CTiffFieldInfo, field_bit) == 12);
    assert!(offset_of!(CTiffFieldInfo, field_oktochange) == 14);
    assert!(offset_of!(CTiffFieldInfo, field_passcount) == 15);
    assert!(offset_of!(CTiffFieldInfo, field_name) == 16);

    assert!(size_of::<CTiffField>() == 40);
    assert!(align_of::<CTiffField>() == 8);
    assert!(offset_of!(CTiffField, field_tag) == 0);
    assert!(offset_of!(CTiffField, field_readcount) == 4);
    assert!(offset_of!(CTiffField, field_writecount) == 6);
    assert!(offset_of!(CTiffField, field_type) == 8);
    assert!(offset_of!(CTiffField, field_anonymous) == 12);
    assert!(offset_of!(CTiffField, set_get_field_type) == 16);
    assert!(offset_of!(CTiffField, field_bit) == 20);
    assert!(offset_of!(CTiffField, field_oktochange) == 22);
    assert!(offset_of!(CTiffField, field_passcount) == 23);
    assert!(offset_of!(CTiffField, field_name) == 24);
    assert!(offset_of!(CTiffField, field_subfields) == 32);

    assert!(size_of::<CTiffFieldArray>() == 24);
    assert!(align_of::<CTiffFieldArray>() == 8);
    assert!(offset_of!(CTiffFieldArray, array_type) == 0);
    assert!(offset_of!(CTiffFieldArray, allocated_size) == 4);
    assert!(offset_of!(CTiffFieldArray, count) == 8);
    assert!(offset_of!(CTiffFieldArray, fields) == 16);

    assert!(size_of::<CTiffOpenOptions>() == 56);
    assert!(align_of::<CTiffOpenOptions>() == 8);
    assert!(offset_of!(CTiffOpenOptions, errorhandler) == 0);
    assert!(offset_of!(CTiffOpenOptions, errorhandler_user_data) == 8);
    assert!(offset_of!(CTiffOpenOptions, warnhandler) == 16);
    assert!(offset_of!(CTiffOpenOptions, warnhandler_user_data) == 24);
    assert!(offset_of!(CTiffOpenOptions, max_single_mem_alloc) == 32);
    assert!(offset_of!(CTiffOpenOptions, max_cumulated_mem_alloc) == 40);
    assert!(offset_of!(CTiffOpenOptions, warn_about_unknown_tags) == 48);
};

/// Client I/O callback pointers stored on [`TiffHandle`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ClientProcs {
    /// Read callback (`TIFFGetReadProc`).
    pub read_proc: TIFFReadWriteProc,
    /// Write callback (`TIFFGetWriteProc`).
    pub write_proc: TIFFReadWriteProc,
    /// Seek callback (`TIFFGetSeekProc`).
    pub seek_proc: TIFFSeekProc,
    /// Close callback (`TIFFGetCloseProc`).
    pub close_proc: TIFFCloseProc,
    /// Size callback (`TIFFGetSizeProc`).
    pub size_proc: TIFFSizeProc,
    /// Map-file callback (`TIFFGetMapFileProc`).
    pub map_proc: TIFFMapFileProc,
    /// Unmap-file callback (`TIFFGetUnmapFileProc`).
    pub unmap_proc: TIFFUnmapFileProc,
}

/// Snapshot of open-time limits and per-handle diagnostic callbacks stored on [`TiffHandle`].
#[derive(Debug, Clone, Copy, Default)]
pub struct HandleOpenOpts {
    /// Maximum single allocation limit in bytes (`0` = unlimited).
    pub max_single_mem_alloc: usize,
    /// Maximum cumulated allocation limit in bytes (`0` = unlimited).
    pub max_cumulated_mem_alloc: usize,
    /// Whether unknown-tag warnings are enabled.
    pub warn_about_unknown_tags: bool,
    /// Per-handle `ExtR` error handler.
    pub errorhandler: TIFFErrorHandlerExtR,
    /// User data pointer for `errorhandler` stored as `usize`.
    pub errorhandler_user_data: usize,
    /// Per-handle `ExtR` warning handler.
    pub warnhandler: TIFFErrorHandlerExtR,
    /// User data pointer for `warnhandler` stored as `usize`.
    pub warnhandler_user_data: usize,
}

impl HandleOpenOpts {
    /// Converts a nullable C `CTiffOpenOptions` reference to [`HandleOpenOpts`] + [`OpenOptions`].
    pub fn from_c_opts(opts: Option<&CTiffOpenOptions>) -> (Self, OpenOptions) {
        let Some(c) = opts else {
            return (Self::default(), OpenOptions::default());
        };
        let mut rust_opts = OpenOptions::new().with_warn_about_unknown_tags(c.warn_about_unknown_tags != 0);
        rust_opts.set_max_single_mem_alloc_ssize(c.max_single_mem_alloc);
        rust_opts.set_max_cumulated_mem_alloc_ssize(c.max_cumulated_mem_alloc);
        let handle_opts = Self {
            max_single_mem_alloc: rust_opts.max_single_mem_alloc,
            max_cumulated_mem_alloc: rust_opts.max_cumulated_mem_alloc,
            warn_about_unknown_tags: rust_opts.warn_about_unknown_tags,
            errorhandler: c.errorhandler,
            errorhandler_user_data: c.errorhandler_user_data as usize,
            warnhandler: c.warnhandler,
            warnhandler_user_data: c.warnhandler_user_data as usize,
        };
        (handle_opts, rust_opts)
    }
}

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct ArenaWord([u8; 16]);

const DEFAULT_ARENA_WORDS: usize = 256; // 4 KiB per chunk

#[derive(Debug, Clone, Copy)]
struct StrileCacheEntry {
    dir_gen: u64,
    ptr: *const u64,
    len: usize,
    tracked_bytes: usize,
}

/// Per-directory scratch arena with isolated per-tag allocation slots so mutating or unsetting
/// one tag only frees that tag's buffers and preserves all unrelated `TIFFGetField` pointers
/// until directory changes, frees, or closes.
pub struct DirScratchArena {
    chunks: Vec<(*mut ArenaWord, usize, usize)>,
    tag_chunks: BTreeMap<u32, Vec<(*mut ArenaWord, usize)>>,
    strile_cache: BTreeMap<u32, StrileCacheEntry>,
    /// Fallback storage for out-of-range pseudo/predictor values accepted for C ABI parity (`F21`).
    pub deferred_pseudo_tags: BTreeMap<u32, tiff_io::tag_value::TagValue>,
}

impl Default for DirScratchArena {
    fn default() -> Self {
        Self::new()
    }
}

impl DirScratchArena {
    /// Creates an empty [`DirScratchArena`] with no heap allocation until first use.
    pub const fn new() -> Self {
        Self {
            chunks: Vec::new(),
            tag_chunks: BTreeMap::new(),
            strile_cache: BTreeMap::new(),
            deferred_pseudo_tags: BTreeMap::new(),
        }
    }

    /// Allocates `size.max(1)` bytes aligned to `align.clamp(1, 16)` inside owned chunks.
    pub fn alloc_raw(&mut self, size: usize, align: usize) -> *mut u8 {
        let a = align.clamp(1, 16);
        let sz = size.max(1);

        if let Some((ptr, cap_words, used)) = self.chunks.last_mut() {
            let cap_bytes = *cap_words * size_of::<ArenaWord>();
            let aligned = (*used + (a - 1)) & !(a - 1);
            if let Some(end) = aligned.checked_add(sz) {
                if end <= cap_bytes {
                    *used = end;
                    // SAFETY: `aligned + sz <= cap_bytes`, strictly within the boxed slice.
                    return unsafe { (*ptr as *mut u8).add(aligned) };
                }
            }
        }

        let words_needed = sz.div_ceil(size_of::<ArenaWord>()).max(DEFAULT_ARENA_WORDS);
        let boxed: Box<[ArenaWord]> = vec![ArenaWord([0_u8; 16]); words_needed].into_boxed_slice();
        let raw_slice = Box::into_raw(boxed);
        let raw_elem = raw_slice as *mut ArenaWord;
        self.chunks.push((raw_elem, words_needed, sz));
        raw_elem as *mut u8
    }

    fn alloc_raw_for_tag(&mut self, tag: u32, size: usize) -> *mut u8 {
        let sz = size.max(1);
        let words_needed = sz.div_ceil(size_of::<ArenaWord>()).max(1);
        let boxed: Box<[ArenaWord]> = vec![ArenaWord([0_u8; 16]); words_needed].into_boxed_slice();
        let raw_elem = Box::into_raw(boxed) as *mut ArenaWord;
        self.tag_chunks.entry(tag).or_default().push((raw_elem, words_needed));
        raw_elem as *mut u8
    }

    /// Copies a `Copy` slice into stable arena memory and returns its starting pointer.
    pub fn alloc_copy_slice<T: Copy>(&mut self, items: &[T]) -> *mut T {
        let bytes = size_of_val(items);
        let raw = self.alloc_raw(bytes, align_of::<T>()) as *mut T;
        if !items.is_empty() {
            // SAFETY: `raw` is aligned to `align_of::<T>().min(16)` with room for `items.len()` elements.
            unsafe {
                std::ptr::copy_nonoverlapping(items.as_ptr(), raw, items.len());
            }
        }
        raw
    }

    /// Copies a `Copy` slice into an isolated allocation slot owned by `tag`.
    pub fn alloc_copy_slice_for_tag<T: Copy>(&mut self, tag: u32, items: &[T]) -> *mut T {
        let bytes = size_of_val(items);
        let raw = self.alloc_raw_for_tag(tag, bytes) as *mut T;
        if !items.is_empty() {
            // SAFETY: `raw` is 16-byte aligned (matching `ArenaWord`) with room for `items.len()` elements.
            unsafe {
                std::ptr::copy_nonoverlapping(items.as_ptr(), raw, items.len());
            }
        }
        raw
    }

    /// Copies `s` with a trailing NUL byte into arena memory and returns a `const char *`.
    pub fn alloc_c_str(&mut self, s: &str) -> *const c_char {
        let bytes = s.as_bytes();
        let raw = self.alloc_raw(bytes.len() + 1, 1);
        // SAFETY: `raw` has at least `bytes.len() + 1` bytes allocated.
        unsafe {
            if !bytes.is_empty() {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), raw, bytes.len());
            }
            *raw.add(bytes.len()) = 0;
        }
        raw as *const c_char
    }

    /// Frees only the allocation slot owned by `tag`, returning any tracked strile cache bytes.
    pub fn free_tag(&mut self, tag: u32) -> usize {
        self.deferred_pseudo_tags.remove(&tag);
        if let Some(slots) = self.tag_chunks.remove(&tag) {
            for (ptr, cap_words) in slots {
                // SAFETY: Each pointer/len pair came from `Box::<[ArenaWord]>::into_raw`.
                unsafe {
                    let slice_ptr = std::ptr::slice_from_raw_parts_mut(ptr, cap_words);
                    drop(Box::from_raw(slice_ptr));
                }
            }
        }
        self.strile_cache
            .remove(&tag)
            .map_or(0, |entry| entry.tracked_bytes)
    }

    /// Returns a cached strile array pointer/length for `(tag, dir_gen)` if valid.
    pub fn cached_strile(&self, tag: u32, dir_gen: u64) -> Option<(*const u64, usize)> {
        self.strile_cache
            .get(&tag)
            .filter(|e| e.dir_gen == dir_gen)
            .map(|e| (e.ptr, e.len))
    }

    /// Stores a copied strile array in `tag`'s slot and records its `tracked_bytes` for
    /// generation `dir_gen`.
    pub fn store_strile_cache(
        &mut self,
        tag: u32,
        dir_gen: u64,
        vals: &[u64],
        tracked_bytes: usize,
    ) -> *const u64 {
        let ptr: *const u64 = if vals.is_empty() {
            null()
        } else {
            self.alloc_copy_slice_for_tag(tag, vals).cast_const()
        };
        self.strile_cache.insert(
            tag,
            StrileCacheEntry {
                dir_gen,
                ptr,
                len: vals.len(),
                tracked_bytes,
            },
        );
        ptr
    }

    /// Frees all cached strile array slots (`Strip*`/`Tile*`) and returns total tracked bytes freed.
    pub fn invalidate_strile_caches(&mut self) -> usize {
        let strile_tags: Vec<u32> = self.strile_cache.keys().copied().collect();
        let mut freed = 0_usize;
        for tag in strile_tags {
            freed = freed.saturating_add(self.free_tag(tag));
        }
        freed
    }

    /// Returns the number of allocated backing chunks across untagged and per-tag slots.
    pub fn chunk_count(&self) -> usize {
        self.chunks.len() + self.tag_chunks.values().map(Vec::len).sum::<usize>()
    }

    /// Frees all allocated chunks and per-tag slots, returning total tracked strile bytes freed.
    pub fn clear_and_take_tracked(&mut self) -> usize {
        for (ptr, cap_words, _) in self.chunks.drain(..) {
            // SAFETY: Each pointer/len pair came from `Box::<[ArenaWord]>::into_raw` and has not been freed.
            unsafe {
                let slice_ptr = std::ptr::slice_from_raw_parts_mut(ptr, cap_words);
                drop(Box::from_raw(slice_ptr));
            }
        }
        let tags = std::mem::take(&mut self.tag_chunks);
        for (_, slots) in tags {
            for (ptr, cap_words) in slots {
                // SAFETY: Each pointer/len pair came from `Box::<[ArenaWord]>::into_raw`.
                unsafe {
                    let slice_ptr = std::ptr::slice_from_raw_parts_mut(ptr, cap_words);
                    drop(Box::from_raw(slice_ptr));
                }
            }
        }
        self.deferred_pseudo_tags.clear();
        let mut tracked = 0_usize;
        for (_, entry) in std::mem::take(&mut self.strile_cache) {
            tracked = tracked.saturating_add(entry.tracked_bytes);
        }
        tracked
    }

    /// Frees all allocated chunks and per-tag slots, invalidating all pointers previously handed out.
    pub fn clear(&mut self) {
        let _ = self.clear_and_take_tracked();
    }
}

impl Drop for DirScratchArena {
    fn drop(&mut self) {
        self.clear();
    }
}

struct CachedFieldStorage {
    c_field: CTiffField,
    _name: *mut c_char,
    _subfields_arr: *mut CTiffFieldArray,
    _subfields_storage: Vec<*mut CachedFieldStorage>,
}

impl Drop for CachedFieldStorage {
    fn drop(&mut self) {
        let arr_ptr = std::mem::replace(&mut self._subfields_arr, null_mut());
        if !arr_ptr.is_null() {
            // SAFETY: `arr_ptr` came from `Box::into_raw` in `alloc_cached_field`.
            let arr = unsafe { Box::from_raw(arr_ptr) };
            if !arr.fields.is_null() && arr.count > 0 {
                // SAFETY: `arr.fields` came from `Box<[CTiffField]>::into_boxed_slice` of length `arr.count`.
                unsafe {
                    let slice_ptr =
                        std::ptr::slice_from_raw_parts_mut(arr.fields, arr.count as usize);
                    drop(Box::from_raw(slice_ptr));
                }
            }
        }
        for sub_ptr in self._subfields_storage.drain(..) {
            free_cached_storage(sub_ptr);
        }
        let name_ptr = std::mem::replace(&mut self._name, null_mut());
        if !name_ptr.is_null() {
            // SAFETY: `name_ptr` came from `CString::into_raw` in `alloc_cached_field`.
            unsafe {
                drop(CString::from_raw(name_ptr));
            }
        }
    }
}

fn build_c_str_sanitized(s: &str) -> CString {
    let clean: Vec<u8> = s.bytes().filter(|&b| b != 0).collect();
    // SAFETY: Interior NUL bytes were stripped above.
    unsafe { CString::from_vec_unchecked(clean) }
}

fn alloc_cached_field(desc: &FieldDescriptor) -> *mut CachedFieldStorage {
    let name_raw = build_c_str_sanitized(desc.name.as_ref()).into_raw();

    let mut sub_ptrs = Vec::new();
    let mut sub_c_fields = Vec::new();
    let mut sub_array_ptr: *mut CTiffFieldArray = null_mut();

    if let Some(sub_descs) = &desc.sub_fields {
        for sub in sub_descs {
            let sp = alloc_cached_field(sub);
            // SAFETY: `sp` was just created via `Box::into_raw` and is uniquely owned here.
            sub_c_fields.push(unsafe { (*sp).c_field });
            sub_ptrs.push(sp);
        }
        let mut fields_slice = sub_c_fields.into_boxed_slice();
        let fields_ptr = fields_slice.as_mut_ptr();
        let count = fields_slice.len() as u32;
        std::mem::forget(fields_slice);
        let arr = Box::new(CTiffFieldArray {
            array_type: 3, // tfiatOther
            allocated_size: 0,
            count,
            fields: fields_ptr,
        });
        sub_array_ptr = Box::into_raw(arr);
    }

    let c_field = CTiffField {
        field_tag: desc.tag,
        field_readcount: desc.read_count_raw() as i16,
        field_writecount: desc.write_count_raw() as i16,
        field_type: c_int::from(desc.field_type as u16),
        field_anonymous: u32::from(desc.is_anonymous),
        set_get_field_type: desc.set_get_type as c_int,
        field_bit: desc.field_bit,
        field_oktochange: u8::from(desc.ok_to_change),
        field_passcount: u8::from(desc.pass_count),
        field_name: name_raw.cast_const(),
        field_subfields: sub_array_ptr,
    };

    Box::into_raw(Box::new(CachedFieldStorage {
        c_field,
        _name: name_raw,
        _subfields_arr: sub_array_ptr,
        _subfields_storage: sub_ptrs,
    }))
}

struct FieldCacheEntry {
    ptr: *mut CachedFieldStorage,
    desc: FieldDescriptor,
}

/// Stable heap cache mapping `(tag, field_type)` to `*const CTiffField` (`TIFFField *`).
///
/// Unchanged descriptors are reused across directories and `TIFFMergeFieldInfo` calls so memory
/// stays bounded across multi-page files; entries are moved to `retired` only when replaced by a
/// changed descriptor so previously returned pointers stay valid until handle destruction.
pub struct FieldCache {
    active: BTreeMap<(u32, u16), FieldCacheEntry>,
    retired: Vec<*mut CachedFieldStorage>,
}

impl Default for FieldCache {
    fn default() -> Self {
        Self::new()
    }
}

impl FieldCache {
    /// Creates an empty [`FieldCache`].
    pub const fn new() -> Self {
        Self {
            active: BTreeMap::new(),
            retired: Vec::new(),
        }
    }

    /// Returns a stable `*const CTiffField` pointer for `desc`, reusing an identical existing
    /// entry when present and retiring any replaced descriptor.
    pub fn get_or_insert(&mut self, desc: &FieldDescriptor) -> *const CTiffField {
        let key = (desc.tag, desc.field_type as u16);
        if let Some(entry) = self.active.get(&key) {
            if &entry.desc == desc {
                // SAFETY: `entry.ptr` stays valid in `self.active` or `self.retired` until `Drop`.
                return unsafe { &(*entry.ptr).c_field as *const CTiffField };
            }
        }
        let ptr = alloc_cached_field(desc);
        if let Some(old) = self.active.insert(
            key,
            FieldCacheEntry {
                ptr,
                desc: desc.clone(),
            },
        ) {
            self.retired.push(old.ptr);
        }
        // SAFETY: `ptr` was just allocated via `Box::into_raw`.
        unsafe { &(*ptr).c_field as *const CTiffField }
    }

    /// Returns the number of retired descriptors currently kept alive until close.
    pub fn retired_count(&self) -> usize {
        self.retired.len()
    }

    /// Compatibility hook on registry mutations; unchanged active entries remain reusable on
    /// subsequent lookups while changed descriptors are retired on replacement.
    pub fn invalidate(&mut self) {}

    /// Frees all cached and retired `CTiffField` allocations.
    pub fn clear_all(&mut self) {
        let old = std::mem::take(&mut self.active);
        for (_, entry) in old {
            free_cached_storage(entry.ptr);
        }
        for ptr in self.retired.drain(..) {
            free_cached_storage(ptr);
        }
    }
}

fn free_cached_storage(ptr: *mut CachedFieldStorage) {
    if !ptr.is_null() {
        // SAFETY: `ptr` came from `Box::into_raw` in `alloc_cached_field`; `Drop` handles subfields.
        unsafe {
            drop(Box::from_raw(ptr));
        }
    }
}

impl Drop for FieldCache {
    fn drop(&mut self) {
        self.clear_all();
    }
}

thread_local! {
    static ACTIVE_EXTENDER_STACK: RefCell<Vec<(usize, *mut FieldRegistry)>> =
        const { RefCell::new(Vec::new()) };
}

/// RAII guard popping an entry from the thread-local active tag-extender stack on drop.
pub struct ActiveExtenderGuard {
    expected_len: usize,
}

impl Drop for ActiveExtenderGuard {
    fn drop(&mut self) {
        ACTIVE_EXTENDER_STACK.with(|stack| {
            let mut s = stack.borrow_mut();
            if s.len() == self.expected_len {
                let _ = s.pop();
            }
        });
    }
}

/// Pushes `(tif, reg)` onto the thread-local active tag-extender stack so `TIFFExtendProc`
/// calling `TIFFMergeFieldInfo(tif, ...)` mutates the active [`FieldRegistry`] directly without
/// re-borrowing `handle.pipe`.
///
/// # Safety
///
/// `reg` must remain valid and uniquely accessible until the returned [`ActiveExtenderGuard`]
/// is dropped.
pub unsafe fn push_active_extender(
    tif: *mut TiffHandle,
    reg: *mut FieldRegistry,
) -> ActiveExtenderGuard {
    let len = ACTIVE_EXTENDER_STACK.with(|stack| {
        let mut s = stack.borrow_mut();
        s.push((tif as usize, reg));
        s.len()
    });
    ActiveExtenderGuard { expected_len: len }
}

/// Returns the active [`FieldRegistry`] pointer if `tif` is currently executing a tag extender.
pub fn active_extender_registry(tif: *const TiffHandle) -> Option<*mut FieldRegistry> {
    let key = tif as usize;
    ACTIVE_EXTENDER_STACK.with(|stack| {
        let s = stack.borrow();
        s.iter()
            .rev()
            .find(|(handle_ptr, _)| *handle_ptr == key)
            .map(|(_, reg)| *reg)
    })
}

static GLOBAL_C_TAG_EXTENDER: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// Installs the global C `TIFFExtendProc` callback (`TIFFSetTagExtender`), returning the
/// previously installed callback.
pub fn set_c_tag_extender(extender: TIFFExtendProc) -> TIFFExtendProc {
    let ptr = match extender {
        Some(f) => f as *mut c_void,
        None => null_mut(),
    };
    let prev = GLOBAL_C_TAG_EXTENDER.swap(ptr, Ordering::AcqRel);
    if prev.is_null() {
        None
    } else {
        // SAFETY: Pointer came from a valid `TIFFExtendProc` function pointer of identical size.
        Some(unsafe {
            std::mem::transmute::<*mut c_void, unsafe extern "C-unwind" fn(*mut TiffHandle)>(prev)
        })
    }
}

/// Returns the currently installed global C `TIFFExtendProc` callback.
pub fn get_c_tag_extender() -> TIFFExtendProc {
    let ptr = GLOBAL_C_TAG_EXTENDER.load(Ordering::Acquire);
    if ptr.is_null() {
        None
    } else {
        // SAFETY: Pointer came from a valid `TIFFExtendProc` function pointer of identical size.
        Some(unsafe {
            std::mem::transmute::<*mut c_void, unsafe extern "C-unwind" fn(*mut TiffHandle)>(ptr)
        })
    }
}

/// Constructs a per-document [`DocTagExtender`] bridging C `TIFFExtendProc` callbacks into
/// [`TiffDocument::default_directory`] via the thread-local active-extender stack.
pub fn make_c_doc_tag_extender(tif_ptr_slot: Arc<AtomicUsize>) -> DocTagExtender {
    Arc::new(move |reg, _identity| {
        let Some(ext) = get_c_tag_extender() else {
            return Ok(());
        };
        let tif_ptr = tif_ptr_slot.load(Ordering::Acquire) as *mut TiffHandle;
        if tif_ptr.is_null() {
            return Ok(());
        }
        // SAFETY: Reset tag methods to defaults before each extender invocation so
        // chaining clients (which save `*TIFFAccessTagMethods(tif)`) never self-loop.
        unsafe {
            *(*tif_ptr).tag_methods.get() = CTiffTagMethods::default();
        }
        // SAFETY: `reg` stays uniquely borrowed across `ext(tif_ptr)` until `_guard` drops.
        let _guard = unsafe { push_active_extender(tif_ptr, reg as *mut FieldRegistry) };
        // SAFETY: Caller installed a valid `TIFFExtendProc` expecting a live `TIFF *`.
        unsafe { ext(tif_ptr) };
        Ok(())
    })
}

/// Ensures `pipe` resets its directory caches cleanly via `TiffDocument::free_directory` too.
#[allow(dead_code)]
pub fn cleanup_handle_doc_caches(doc: &mut TiffDocument) {
    doc.free_directory();
}

/// [`ClientIoOps`] implementation delegating positional/callback I/O to C `TIFF*Proc` pointers
/// and sharing live `clientdata` via [`Arc<AtomicUsize>`].
pub struct CClientIoOps {
    clientdata: Arc<AtomicUsize>,
    read_proc: TIFFReadWriteProc,
    write_proc: TIFFReadWriteProc,
    seek_proc: TIFFSeekProc,
    close_proc: TIFFCloseProc,
    size_proc: TIFFSizeProc,
}

impl CClientIoOps {
    /// Constructs a [`CClientIoOps`] adapter around C client I/O callbacks.
    pub fn new(clientdata: Arc<AtomicUsize>, procs: ClientProcs) -> Self {
        Self {
            clientdata,
            read_proc: procs.read_proc,
            write_proc: procs.write_proc,
            seek_proc: procs.seek_proc,
            close_proc: procs.close_proc,
            size_proc: procs.size_proc,
        }
    }

    fn current_clientdata(&self) -> ThandleT {
        self.clientdata.load(Ordering::Acquire) as ThandleT
    }
}

impl ClientIoOps for CClientIoOps {
    fn read(&mut self, buf: &mut [u8]) -> TiffResult<usize> {
        let Some(read_fn) = self.read_proc else {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Unsupported,
                message: "NULL TIFFReadWriteProc (read)".into(),
            });
        };
        let Ok(len) = TmsizeT::try_from(buf.len()) else {
            return Err(TiffError::integer_overflow("CClientIoOps::read"));
        };
        let cd = self.current_clientdata();
        // SAFETY: Caller-supplied C read proc receives valid `buf.as_mut_ptr()` for `len` bytes.
        let got = unsafe { read_fn(cd, buf.as_mut_ptr() as *mut c_void, len) };
        if got < 0 || got > len {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: format!("TIFFReadProc failed (returned {got})"),
            });
        }
        Ok(got as usize)
    }

    fn write(&mut self, buf: &[u8]) -> TiffResult<usize> {
        let Some(write_fn) = self.write_proc else {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Unsupported,
                message: "NULL TIFFReadWriteProc (write)".into(),
            });
        };
        let Ok(len) = TmsizeT::try_from(buf.len()) else {
            return Err(TiffError::integer_overflow("CClientIoOps::write"));
        };
        let cd = self.current_clientdata();
        // SAFETY: Caller-supplied C write proc receives valid `buf.as_ptr()` for `len` bytes.
        let written = unsafe { write_fn(cd, buf.as_ptr() as *mut c_void, len) };
        if written < 0 || written > len {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: format!("TIFFWriteProc failed (returned {written})"),
            });
        }
        Ok(written as usize)
    }

    fn seek(&mut self, offset: u64, origin: SeekOrigin) -> TiffResult<u64> {
        let Some(seek_fn) = self.seek_proc else {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Unsupported,
                message: "NULL TIFFSeekProc".into(),
            });
        };
        let cd = self.current_clientdata();
        // SAFETY: `origin as c_int` is POSIX `SEEK_SET`/`SEEK_CUR`/`SEEK_END`.
        let res = unsafe { seek_fn(cd, offset, origin as c_int) };
        if res == u64::MAX {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: "TIFFSeekProc returned error (-1)".into(),
            });
        }
        Ok(res)
    }

    fn close(&mut self) -> TiffResult<()> {
        let Some(close_fn) = self.close_proc else {
            return Ok(());
        };
        let cd = self.current_clientdata();
        // SAFETY: Caller-supplied C close proc receives current `clientdata`.
        let rc = unsafe { close_fn(cd) };
        if rc < 0 {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: format!("TIFFCloseProc failed (returned {rc})"),
            });
        }
        Ok(())
    }

    fn size(&mut self) -> TiffResult<u64> {
        let Some(size_fn) = self.size_proc else {
            return Ok(0);
        };
        let cd = self.current_clientdata();
        // SAFETY: Caller-supplied C size proc receives current `clientdata`.
        let sz = unsafe { size_fn(cd) };
        if sz == u64::MAX {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: "TIFFSizeProc returned error (-1)".into(),
            });
        }
        Ok(sz)
    }
}

/// Diagnostic bridge forwarding [`Diagnostic`] `fmt` and typed [`DiagArg`] values to
/// `libtiff_rs_dispatch_diag` (`ExtR` handler -> global handlers with `va_copy`).
pub struct CapiDiagnosticHandler {
    tif_ptr: Arc<AtomicUsize>,
    clientdata: Arc<AtomicUsize>,
    ext_error_handler: TIFFErrorHandlerExtR,
    ext_error_user_data: usize,
    ext_warn_handler: TIFFErrorHandlerExtR,
    ext_warn_user_data: usize,
}

impl CapiDiagnosticHandler {
    /// Creates a [`CapiDiagnosticHandler`] tied to handle open options and shared pointers.
    pub fn new(
        tif_ptr: Arc<AtomicUsize>,
        clientdata: Arc<AtomicUsize>,
        opts: HandleOpenOpts,
    ) -> Self {
        Self {
            tif_ptr,
            clientdata,
            ext_error_handler: opts.errorhandler,
            ext_error_user_data: opts.errorhandler_user_data,
            ext_warn_handler: opts.warnhandler,
            ext_warn_user_data: opts.warnhandler_user_data,
        }
    }

    /// Emits a diagnostic directly through the C `ExtR` + global error/warning pipeline.
    pub fn dispatch_diag(&self, diag: &Diagnostic) {
        let module_c = build_c_str_sanitized(&diag.module);
        let fmt_c = build_c_str_sanitized(diag.fmt);
        let tif = self.tif_ptr.load(Ordering::Acquire) as *mut TiffHandle;
        let cd = self.clientdata.load(Ordering::Acquire) as ThandleT;
        let (is_error, ext_handler, ext_user_data) = if !diag.is_warning {
            (
                1 as c_int,
                self.ext_error_handler,
                self.ext_error_user_data as *mut c_void,
            )
        } else {
            (
                0 as c_int,
                self.ext_warn_handler,
                self.ext_warn_user_data as *mut c_void,
            )
        };

        let mut str_storage: Vec<CString> = Vec::new();
        let mut kinds: Vec<u32> = Vec::with_capacity(diag.args.len());
        let mut ivals: Vec<u64> = Vec::with_capacity(diag.args.len());
        let mut dvals: Vec<f64> = Vec::with_capacity(diag.args.len());
        let mut svals: Vec<*const c_char> = Vec::with_capacity(diag.args.len());
        let mut has_f64 = false;

        for arg in &diag.args {
            match arg {
                DiagArg::I32(v) => {
                    kinds.push(0);
                    ivals.push((*v as i64) as u64);
                    dvals.push(0.0);
                    svals.push(null());
                }
                DiagArg::U32(v) => {
                    kinds.push(1);
                    ivals.push(u64::from(*v));
                    dvals.push(0.0);
                    svals.push(null());
                }
                DiagArg::I64(v) => {
                    kinds.push(2);
                    ivals.push(*v as u64);
                    dvals.push(0.0);
                    svals.push(null());
                }
                DiagArg::U64(v) => {
                    kinds.push(3);
                    ivals.push(*v);
                    dvals.push(0.0);
                    svals.push(null());
                }
                DiagArg::F64(v) => {
                    has_f64 = true;
                    kinds.push(4);
                    ivals.push(0);
                    dvals.push(*v);
                    svals.push(null());
                }
                DiagArg::Str(s) => {
                    kinds.push(5);
                    ivals.push(0);
                    dvals.push(0.0);
                    str_storage.push(build_c_str_sanitized(s));
                    // Pointer patched in second pass once `str_storage` will no longer reallocate.
                    svals.push(null());
                }
            }
        }
        let mut str_idx = 0;
        for (i, &k) in kinds.iter().enumerate() {
            if k == 5 {
                svals[i] = str_storage[str_idx].as_ptr();
                str_idx += 1;
            }
        }

        // Preserve exact upstream `fmt` up to 6 non-float args or 3 mixed args; fallback only beyond,
        // or on 32-bit targets when 64-bit integers are present (avoiding `uintptr_t` truncation).
        let has_64 = kinds.iter().any(|&k| k == 2 || k == 3);
        let use_formatted_fallback = kinds.len() > 6
            || (has_f64 && kinds.len() > 3)
            || (cfg!(target_pointer_width = "32") && has_64);
        if use_formatted_fallback {
            let formatted = build_c_str_sanitized(&diag.format_message());
            let pct_s = c"%s";
            let k_str = [5_u32];
            let i_zero = [0_u64];
            let d_zero = [0.0_f64];
            let s_ptr = [formatted.as_ptr()];
            // SAFETY: Valid NUL-terminated strings and single-element arrays passed to C dispatcher.
            unsafe {
                libtiff_rs_dispatch_diag(
                    is_error,
                    tif,
                    cd,
                    ext_handler,
                    ext_user_data,
                    module_c.as_ptr(),
                    pct_s.as_ptr(),
                    1,
                    k_str.as_ptr(),
                    i_zero.as_ptr(),
                    d_zero.as_ptr(),
                    s_ptr.as_ptr(),
                );
            }
        } else {
            // SAFETY: All strings and slice pointers stay valid for the duration of this C call.
            unsafe {
                libtiff_rs_dispatch_diag(
                    is_error,
                    tif,
                    cd,
                    ext_handler,
                    ext_user_data,
                    module_c.as_ptr(),
                    fmt_c.as_ptr(),
                    kinds.len() as u32,
                    kinds.as_ptr(),
                    ivals.as_ptr(),
                    dvals.as_ptr(),
                    svals.as_ptr(),
                );
            }
        }
    }
}

impl DiagnosticHandler for CapiDiagnosticHandler {
    fn emit(&self, diag: &Diagnostic) {
        self.dispatch_diag(diag);
    }
}

/// Top-level opaque C `TIFF` handle with interior-mutable slots so C callbacks invoked across
/// FFI boundaries (`CClientIoOps`, diagnostics, tag extenders, and RGBA hooks) can safely query
/// mirrored handle metadata via `Cell`s without encountering `RefCell` borrow conflicts on `pipe`.
#[repr(C)]
pub struct TiffHandle {
    /// Active NUL-terminated file name returned by `TIFFFileName` (owned raw `CString` pointer).
    pub filename: Cell<*mut c_char>,
    /// Historical file names kept alive as raw `CString` pointers so `TIFFSetFileName` returns stay stable.
    pub retired_filenames: RefCell<Vec<*mut c_char>>,
    /// Raw POSIX open-mode integer returned by `TIFFGetMode` / `TIFFSetMode`.
    pub raw_mode_int: Cell<c_int>,
    /// Associated POSIX file descriptor returned by `TIFFFileno` / `TIFFSetFileno`.
    pub fileno: Cell<c_int>,
    /// Shared opaque `thandle_t` (`clientdata`) atomic slot synced with `CClientIoOps` and diagnostics.
    pub clientdata: Arc<AtomicUsize>,
    /// Shared pointer back to this heap-allocated `TiffHandle` (0 before binding / after close).
    pub tif_ptr_slot: Arc<AtomicUsize>,
    /// Client I/O callback table.
    pub procs: Cell<ClientProcs>,
    /// Open-time resource limits and per-handle diagnostic callbacks.
    pub open_opts: Cell<HandleOpenOpts>,
    /// Named client info key/value pairs (`TIFFGetClientInfo` / `TIFFSetClientInfo`).
    pub client_info: RefCell<Vec<(CString, *mut c_void)>>,
    /// Embedded `TIFFTagMethods` exposed via `TIFFAccessTagMethods`.
    pub tag_methods: UnsafeCell<CTiffTagMethods>,
    /// Current scanline cursor (`tif_row`).
    pub cur_row: Cell<u32>,
    /// Current strip cursor (`tif_curstrip`).
    pub cur_strip: Cell<u32>,
    /// Current tile cursor (`tif_curtile`).
    pub cur_tile: Cell<u32>,
    /// Per-handle `TIFFTAG_PERSAMPLE` mode for `SMinSampleValue`/`SMaxSampleValue`.
    pub persample: Cell<bool>,
    /// Mirrored `TIFF_BIGTIFF` flag readable without borrowing `pipe`.
    pub is_big_tiff: Cell<bool>,
    /// Mirrored file endianness (`TIFFIsBigEndian`) readable without borrowing `pipe`.
    pub is_big_endian: Cell<bool>,
    /// Mirrored byte-swap (`TIFFIsByteSwapped`) readable without borrowing `pipe`.
    pub is_byte_swapped: Cell<bool>,
    /// Mirrored `TIFFIsTiled` flag readable without borrowing `pipe`.
    pub is_tiled: Cell<bool>,
    /// Mirrored active directory index (`TIFFCurrentDirectory`).
    pub current_directory: Cell<u32>,
    /// Mirrored active directory byte offset (`TIFFCurrentDirOffset`).
    pub current_dir_offset: Cell<u64>,
    /// Whether pixel writing has started in the active directory (enforces `OkToChangeTag`).
    pub been_writing: Cell<bool>,
    /// Monotonically incremented per directory reset for cached strile array reuse.
    pub dir_gen: Cell<u64>,
    /// Whether `TIFFTAG_SGILOGDATAFMT` was explicitly configured on the active directory/codec.
    pub sgilog_datafmt_explicit: Cell<bool>,
    /// Whether `TIFFTAG_PIXARLOGDATAFMT` was explicitly configured on the active directory/codec.
    pub pixarlog_datafmt_explicit: Cell<bool>,
    /// Per-directory `TIFFTAG_FAXFILLFUNC` function pointer pseudo-tag.
    pub fax_fill_func: Cell<*const c_void>,
    /// Underlying codec/I/O pipeline (`None` only transiently if taken on close/cleanup).
    pub pipe: RefCell<Option<TiffPipeline>>,
    /// Per-directory arena keeping borrowed tag values valid across `TIFFGetField` calls.
    pub dir_arena: RefCell<DirScratchArena>,
    /// Per-handle `CTiffField` descriptor cache.
    pub field_cache: RefCell<FieldCache>,
}

impl TiffHandle {
    /// Allocates a [`TiffHandle`] from initial metadata and optional [`TiffPipeline`].
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        filename: &str,
        raw_mode_int: c_int,
        fileno: c_int,
        clientdata: Arc<AtomicUsize>,
        tif_ptr_slot: Arc<AtomicUsize>,
        procs: ClientProcs,
        open_opts: HandleOpenOpts,
        pipe: Option<TiffPipeline>,
    ) -> Self {
        let (is_big_tiff, is_big_endian, is_byte_swapped, is_tiled, current_directory, current_dir_offset) =
            if let Some(ref p) = pipe {
                let d = p.doc();
                (
                    d.is_big_tiff(),
                    d.is_big_endian(),
                    d.is_byte_swapped(),
                    d.is_tiled(),
                    d.current_directory(),
                    d.current_dir_offset(),
                )
            } else {
                (false, false, false, false, u32::MAX, 0)
            };
        Self {
            filename: Cell::new(build_c_str_sanitized(filename).into_raw()),
            retired_filenames: RefCell::new(Vec::new()),
            raw_mode_int: Cell::new(raw_mode_int),
            fileno: Cell::new(fileno),
            clientdata,
            tif_ptr_slot,
            procs: Cell::new(procs),
            open_opts: Cell::new(open_opts),
            client_info: RefCell::new(Vec::new()),
            tag_methods: UnsafeCell::new(CTiffTagMethods::default()),
            cur_row: Cell::new(u32::MAX),
            cur_strip: Cell::new(u32::MAX),
            cur_tile: Cell::new(u32::MAX),
            persample: Cell::new(false),
            is_big_tiff: Cell::new(is_big_tiff),
            is_big_endian: Cell::new(is_big_endian),
            is_byte_swapped: Cell::new(is_byte_swapped),
            is_tiled: Cell::new(is_tiled),
            current_directory: Cell::new(current_directory),
            current_dir_offset: Cell::new(current_dir_offset),
            been_writing: Cell::new(false),
            dir_gen: Cell::new(0),
            sgilog_datafmt_explicit: Cell::new(false),
            pixarlog_datafmt_explicit: Cell::new(false),
            fax_fill_func: Cell::new(null()),
            pipe: RefCell::new(pipe),
            dir_arena: RefCell::new(DirScratchArena::new()),
            field_cache: RefCell::new(FieldCache::new()),
        }
    }

    /// Refreshes mirrored read-only flags from `doc`. When `preserve_cur_dir` is `true`
    /// (for EXIF/GPS/custom directory reads matching upstream), `current_directory` stays unchanged.
    pub fn sync_doc_flags_from_doc(&self, doc: &TiffDocument, preserve_cur_dir: bool) {
        self.is_big_tiff.set(doc.is_big_tiff());
        self.is_big_endian.set(doc.is_big_endian());
        self.is_byte_swapped.set(doc.is_byte_swapped());
        self.is_tiled.set(doc.is_tiled());
        if !preserve_cur_dir {
            self.current_directory.set(doc.current_directory());
        }
        self.current_dir_offset.set(doc.current_dir_offset());
    }

    /// Immutably borrows `self.pipe`, returning [`TiffError::InvalidArgument`] on re-entrancy.
    pub fn borrow_pipe(
        &self,
        module: &str,
    ) -> TiffResult<std::cell::Ref<'_, Option<TiffPipeline>>> {
        self.pipe.try_borrow().map_err(|_| {
            TiffError::invalid_argument(module.to_owned(), "Reentrant TIFF handle access in %s")
        })
    }

    /// Mutably borrows `self.pipe`, returning [`TiffError::InvalidArgument`] on re-entrancy.
    pub fn borrow_pipe_mut(
        &self,
        module: &str,
    ) -> TiffResult<std::cell::RefMut<'_, Option<TiffPipeline>>> {
        self.pipe.try_borrow_mut().map_err(|_| {
            TiffError::invalid_argument(module.to_owned(), "Reentrant TIFF handle access in %s")
        })
    }

    /// Binds `tif_ptr_slot` once the handle has been moved to its stable heap address.
    pub fn bind_self_ptr(&self, this_ptr: *mut Self) {
        self.tif_ptr_slot.store(this_ptr as usize, Ordering::Release);
    }

    /// Returns the NUL-terminated pointer for the current filename (`TIFFFileName`).
    pub fn filename_ptr(&self) -> *const c_char {
        self.filename.get().cast_const()
    }

    /// Replaces the handle filename (`TIFFSetFileName`), retiring the previous string safely and
    /// returning its pointer.
    pub fn set_filename(&self, new_name: &CStr) -> *const c_char {
        let next = new_name.to_owned().into_raw();
        let prev = self.filename.replace(next);
        self.retired_filenames.borrow_mut().push(prev);
        prev.cast_const()
    }

    /// Looks up a named client-info entry (`TIFFGetClientInfo`).
    pub fn get_client_info(&self, name: &CStr) -> *mut c_void {
        self.client_info
            .borrow()
            .iter()
            .find(|(k, _)| k.as_c_str() == name)
            .map_or(null_mut(), |(_, v)| *v)
    }

    /// Inserts or replaces a named client-info entry (`TIFFSetClientInfo`).
    pub fn set_client_info(&self, data: *mut c_void, name: &CStr) {
        let mut list = self.client_info.borrow_mut();
        if let Some((_, slot)) = list.iter_mut().find(|(k, _)| k.as_c_str() == name) {
            *slot = data;
        } else {
            list.push((name.to_owned(), data));
        }
    }

    /// Frees only the arena slot owned by `tag`, reconciling tracked strile bytes if present.
    pub fn free_tag_cache(&self, tag: u32) {
        if let Ok(mut arena) = self.dir_arena.try_borrow_mut() {
            let freed = arena.free_tag(tag);
            drop(arena);
            self.release_tracked_bytes(freed);
        }
    }

    /// Invalidates cached strile C arrays (e.g., on incremental strip/tile writes), reconciling
    /// tracked memory with the document's `AllocTracker`.
    pub fn invalidate_strile_caches(&self) {
        if let Ok(mut arena) = self.dir_arena.try_borrow_mut() {
            let freed = arena.invalidate_strile_caches();
            drop(arena);
            self.release_tracked_bytes(freed);
        }
    }

    pub(crate) fn release_tracked_bytes(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        if let Ok(mut pipe_ref) = self.pipe.try_borrow_mut() {
            if let Some(pipe) = pipe_ref.as_mut() {
                pipe.tracker_mut().record_free(bytes);
            }
        }
    }

    /// Clears directory scratch arena and active field cache on directory switches/cleanup.
    pub fn reset_dir_caches(&self) {
        let tracked = self.dir_arena.borrow_mut().clear_and_take_tracked();
        self.release_tracked_bytes(tracked);
        self.field_cache.borrow_mut().invalidate();
        self.cur_row.set(u32::MAX);
        self.cur_strip.set(u32::MAX);
        self.cur_tile.set(u32::MAX);
        self.been_writing.set(false);
        self.dir_gen.set(self.dir_gen.get().wrapping_add(1));
        self.sgilog_datafmt_explicit.set(false);
        self.pixarlog_datafmt_explicit.set(false);
        self.fax_fill_func.set(null());
    }

    /// Emits a structured [`Diagnostic`] through `ExtR` and global handlers.
    pub fn emit_diag(&self, diag: &Diagnostic) {
        let handler = CapiDiagnosticHandler::new(
            Arc::clone(&self.tif_ptr_slot),
            Arc::clone(&self.clientdata),
            self.open_opts.get(),
        );
        handler.dispatch_diag(diag);
    }

    /// Emits a [`TiffError`] through `TIFFErrorExtR` semantics using handle open options.
    pub fn emit_error(&self, default_module: &str, err: &TiffError) {
        let mut diag = err.to_diagnostic();
        if diag.module.is_empty() && !default_module.is_empty() {
            diag.module = default_module.to_owned().into();
        }
        self.emit_diag(&diag);
    }
}

impl Drop for TiffHandle {
    fn drop(&mut self) {
        let _ = self.dir_arena.get_mut().clear_and_take_tracked();
        self.tif_ptr_slot.store(0, Ordering::Release);
        let cur = self.filename.get();
        if !cur.is_null() {
            self.filename.set(null_mut());
            // SAFETY: `cur` came from `CString::into_raw` and is reclaimed once on `Drop`.
            unsafe {
                drop(CString::from_raw(cur));
            }
        }
        for raw in self.retired_filenames.get_mut().drain(..) {
            if !raw.is_null() {
                // SAFETY: `raw` came from `CString::into_raw` and is reclaimed once on `Drop`.
                unsafe {
                    drop(CString::from_raw(raw));
                }
            }
        }
    }
}

/// Emits `diag` through `tif`'s `ExtR` + global handlers when `tif` is non-null, or through
/// global handlers only when `tif` is null.
///
/// # Safety
///
/// If non-null, `tif` must point to a valid [`TiffHandle`].
pub unsafe fn emit_diagnostic_for_handle(tif: *mut TiffHandle, diag: &Diagnostic) {
    if !tif.is_null() {
        // SAFETY: Caller guarantees `tif` is non-null and points to a valid `TiffHandle`.
        unsafe { (&*tif).emit_diag(diag) };
    } else {
        let handler = CapiDiagnosticHandler::new(
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
            HandleOpenOpts::default(),
        );
        handler.dispatch_diag(diag);
    }
}

#[cold]
fn emit_panic_diag() {
    let diag = Diagnostic::error(
        "libtiff-rs",
        "internal error: %s",
        vec![DiagArg::Str("Rust panic caught".to_owned())],
    );
    // SAFETY: Null handle safely routes through global handlers only.
    unsafe { emit_diagnostic_for_handle(null_mut(), &diag) };
}

/// Runs a fallible operation `f` inside `catch_unwind` over an `extern "C-unwind"` boundary.
///
/// Any `Err(err)` returned by `f` is dispatched via `TiffHandle::emit_error` **outside**
/// `catch_unwind` (and after all `RefCell` borrows inside `f` are dropped), allowing C++ error
/// handlers that throw exceptions (such as VisionWorkbench's handler) to propagate cleanly across
/// `extern "C-unwind"` Rust frames without triggering Rust's foreign-exception abort. If a Rust
/// panic occurs inside `f`, `"internal error: Rust panic caught"` is emitted via the global
/// handler and `default_err_val` is returned.
///
/// Limitation: diagnostics/warnings emitted mid-parse from `TiffDocument` / `TiffPipeline` via
/// `CapiDiagnosticHandler` still execute inside the active `catch_unwind` frame; a C++ exception
/// thrown from a mid-parse warning handler will hit Rust 1.96.1 `catch_unwind`'s foreign-exception
/// abort guard, whereas direct `TIFFError*`/`TIFFWarning*` calls and outer `Err(err)` emissions
/// propagate unobstructed.
///
/// # Safety
///
/// `tif` must be null or a valid pointer to a live [`TiffHandle`].
#[inline]
pub unsafe fn ffi_guard_result<T, F>(
    tif: *mut TiffHandle,
    default_module: &str,
    default_err_val: T,
    f: F,
) -> T
where
    F: FnOnce(&TiffHandle) -> TiffResult<T>,
{
    if tif.is_null() {
        return default_err_val;
    }
    // SAFETY: Caller guarantees non-null `tif` points to a live `TiffHandle`.
    let handle = unsafe { &*tif };
    match catch_unwind(AssertUnwindSafe(|| f(handle))) {
        Ok(Ok(v)) => v,
        Ok(Err(err)) => {
            handle.emit_error(default_module, &err);
            default_err_val
        }
        Err(_) => {
            emit_panic_diag();
            default_err_val
        }
    }
}

/// Runs `f` inside `catch_unwind`, emitting a global diagnostic and returning `default` if a
/// Rust panic is caught before exiting an `extern "C-unwind"` boundary.
#[inline]
pub fn ffi_guard_val<T, F: FnOnce() -> T>(default: T, f: F) -> T {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(_) => {
            emit_panic_diag();
            default
        }
    }
}

/// `catch_unwind` FFI guard returning `0` on caught panic.
#[inline]
pub fn ffi_guard_int<F: FnOnce() -> c_int>(f: F) -> c_int {
    ffi_guard_val(0, f)
}

/// `catch_unwind` FFI guard returning `-1` on caught panic.
#[inline]
pub fn ffi_guard_neg1<F: FnOnce() -> c_int>(f: F) -> c_int {
    ffi_guard_val(-1, f)
}

/// `catch_unwind` FFI guard returning a null mutable pointer on caught panic.
#[inline]
pub fn ffi_guard_ptr<T, F: FnOnce() -> *mut T>(f: F) -> *mut T {
    ffi_guard_val(null_mut(), f)
}

/// `catch_unwind` FFI guard returning a null const pointer on caught panic.
#[inline]
pub fn ffi_guard_const_ptr<T, F: FnOnce() -> *const T>(f: F) -> *const T {
    ffi_guard_val(null(), f)
}

/// `catch_unwind` FFI guard swallowing panics for `void` C ABI functions.
#[inline]
pub fn ffi_guard_void<F: FnOnce()>(f: F) {
    if catch_unwind(AssertUnwindSafe(f)).is_err() {
        emit_panic_diag();
    }
}
