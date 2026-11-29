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

//! Tag, field-info, tag-method, and C variadic bridge FFI entry points.

use std::borrow::Cow;
use std::collections::HashSet;
use std::ffi::{c_char, c_int, c_long, c_void, CStr, CString};
use std::ptr::{self, NonNull};
use std::slice;
use std::sync::{Mutex, OnceLock};

use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::tags::{
    TiffDataType, EXTRASAMPLE_ASSOCALPHA, PHOTOMETRIC_PALETTE, SAMPLEFORMAT_IEEEFP,
    SAMPLEFORMAT_INT, SAMPLEFORMAT_UINT, SAMPLEFORMAT_VOID, TIFFTAG_BITSPERSAMPLE,
    TIFFTAG_COLORMAP, TIFFTAG_DATATYPE, TIFFTAG_DOTRANGE, TIFFTAG_EXTRASAMPLES,
    TIFFTAG_INKNAMES, TIFFTAG_MATTEING, TIFFTAG_NUMBEROFINKS, TIFFTAG_PERSAMPLE, TIFFTAG_PHOTOMETRIC, TIFFTAG_SAMPLEFORMAT, TIFFTAG_SAMPLESPERPIXEL,
    TIFFTAG_SMAXSAMPLEVALUE, TIFFTAG_SMINSAMPLEVALUE, TIFFTAG_STRIPBYTECOUNTS,
    TIFFTAG_STRIPOFFSETS, TIFFTAG_SUBIFD, TIFFTAG_TILEBYTECOUNTS, TIFFTAG_TILEOFFSETS,
    TIFFTAG_TRANSFERFUNCTION,
};
use tiff_io::field::{
    exif_fields, gps_fields, FieldCount, FieldDescriptor, FieldInfo, SetGetFieldType,
};
use tiff_io::tag_value::TagValue;

use crate::handle::{
    self, ffi_guard_const_ptr, ffi_guard_int, ffi_guard_neg1, ffi_guard_ptr, ffi_guard_val,
    ffi_guard_void, CTiffField, CTiffFieldArray, CTiffFieldInfo, CTiffTagMethods, TIFFExtendProc,
    TiffHandle,
};

const TAG_MODULE: &str = "TIFFSetField";
const DATATYPE_VOID: u16 = 0;
const DATATYPE_INT: u16 = 1;
const DATATYPE_UINT: u16 = 2;
const DATATYPE_IEEEFP: u16 = 3;

#[cfg(test)]
#[path = "tag_ffi_tests.rs"]
mod tag_ffi_tests;

// C bridge plan constants shared with `c_shim/variadic_shim.c`.
const LRS_ARG_U8: c_int = 1;
const LRS_ARG_I8: c_int = 2;
const LRS_ARG_U16: c_int = 3;
const LRS_ARG_I16: c_int = 4;
const LRS_ARG_U32: c_int = 5;
const LRS_ARG_I32: c_int = 6;
const LRS_ARG_U64: c_int = 7;
const LRS_ARG_I64: c_int = 8;
const LRS_ARG_FLOAT: c_int = 9;
const LRS_ARG_DOUBLE: c_int = 10;
const LRS_ARG_ASCII: c_int = 11;
const LRS_ARG_U16_PAIR: c_int = 12;
const LRS_ARG_COLORMAP: c_int = 13;
const LRS_ARG_TRANSFERFUNC: c_int = 14;
const LRS_ARG_INKNAMES: c_int = 15;
const LRS_ARG_C0_ARRAY: c_int = 16;
const LRS_ARG_C16_ARRAY: c_int = 17;
const LRS_ARG_C32_ARRAY: c_int = 18;
const LRS_ARG_STRILE_ARRAY: c_int = 19;
const LRS_ARG_PERSAMPLE: c_int = 20;
const LRS_ARG_SAMPLE_EXTREME_SCALAR: c_int = 21;
const LRS_ARG_SAMPLE_EXTREME_ARRAY: c_int = 22;
const LRS_ARG_MATTEING: c_int = 23;
const LRS_ARG_DATATYPE: c_int = 24;

const LRS_ELEM_NONE: c_int = 0;
const LRS_ELEM_ASCII: c_int = 1;
const LRS_ELEM_U8: c_int = 2;
const LRS_ELEM_I8: c_int = 3;
const LRS_ELEM_U16: c_int = 4;
const LRS_ELEM_I16: c_int = 5;
const LRS_ELEM_U32: c_int = 6;
const LRS_ELEM_I32: c_int = 7;
const LRS_ELEM_U64: c_int = 8;
const LRS_ELEM_I64: c_int = 9;
const LRS_ELEM_FLOAT: c_int = 10;
const LRS_ELEM_DOUBLE: c_int = 11;

/// C ABI descriptor passed back to `c_shim/variadic_shim.c` describing how to unpack `va_list`
/// arguments for `TIFFSetField`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct LibtiffRsFieldPlan {
    pub kind: c_int,
    pub expected_count: u32,
    pub elem_kind: c_int,
}

/// Unified C ABI payload passed from `c_shim/variadic_shim.c` into [`libtiff_rs_exec_set_field`]
/// and filled by [`libtiff_rs_exec_get_field`].
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LibtiffRsArgValue {
    pub kind: c_int,
    pub elem_kind: c_int,
    pub count: u32,
    pub u64_val: u64,
    pub i64_val: i64,
    pub f64_val: f64,
    pub pair: [u16; 2],
    pub p0: *const c_void,
    pub p1: *const c_void,
    pub p2: *const c_void,
}

impl Default for LibtiffRsArgValue {
    fn default() -> Self {
        Self {
            kind: 0,
            elem_kind: 0,
            count: 0,
            u64_val: 0,
            i64_val: 0,
            f64_val: 0.0,
            pair: [0, 0],
            p0: ptr::null(),
            p1: ptr::null(),
            p2: ptr::null(),
        }
    }
}

fn setget_sizes(raw: c_int) -> (c_int, c_int) {
    use SetGetFieldType as S;
    let table: &[(SetGetFieldType, c_int, c_int)] = &[
        (S::Ascii, 1, 0),
        (S::Uint8, 1, 0),
        (S::Sint8, 1, 0),
        (S::Uint16, 2, 0),
        (S::Sint16, 2, 0),
        (S::Uint32, 4, 0),
        (S::Sint32, 4, 0),
        (S::Uint64, 8, 0),
        (S::Sint64, 8, 0),
        (S::Float, 4, 0),
        (S::Double, 8, 0),
        (S::Ifd8, 4, 0),
        (S::Int, c_int::try_from(std::mem::size_of::<c_int>()).unwrap_or(4), 0),
        (S::Uint16Pair, 2, 0),
        (S::C0Ascii, 1, 0),
        (S::C0Uint8, 1, 0),
        (S::C0Sint8, 1, 0),
        (S::C0Uint16, 2, 0),
        (S::C0Sint16, 2, 0),
        (S::C0Uint32, 4, 0),
        (S::C0Sint32, 4, 0),
        (S::C0Uint64, 8, 0),
        (S::C0Sint64, 8, 0),
        (S::C0Float, 4, 0),
        (S::C0Double, 8, 0),
        (S::C0Ifd8, 8, 0),
        (S::C16Ascii, 1, 2),
        (S::C16Uint8, 1, 2),
        (S::C16Sint8, 1, 2),
        (S::C16Uint16, 2, 2),
        (S::C16Sint16, 2, 2),
        (S::C16Uint32, 4, 2),
        (S::C16Sint32, 4, 2),
        (S::C16Uint64, 8, 2),
        (S::C16Sint64, 8, 2),
        (S::C16Float, 4, 2),
        (S::C16Double, 8, 2),
        (S::C16Ifd8, 8, 2),
        (S::C32Ascii, 1, 4),
        (S::C32Uint8, 1, 4),
        (S::C32Sint8, 1, 4),
        (S::C32Uint16, 2, 4),
        (S::C32Sint16, 2, 4),
        (S::C32Uint32, 4, 4),
        (S::C32Sint32, 4, 4),
        (S::C32Uint64, 8, 4),
        (S::C32Sint64, 8, 4),
        (S::C32Float, 4, 4),
        (S::C32Double, 8, 4),
        (S::C32Ifd8, 8, 4),
    ];
    for &(sg, elem_sz, cnt_sz) in table {
        if raw == sg as c_int {
            return (elem_sz, cnt_sz);
        }
    }
    (0, 0)
}

static PERSAMPLE_HANDLES: OnceLock<Mutex<HashSet<usize>>> = OnceLock::new();

fn persample_set() -> &'static Mutex<HashSet<usize>> {
    PERSAMPLE_HANDLES.get_or_init(|| Mutex::new(HashSet::new()))
}

fn is_persample(tif: *const TiffHandle) -> bool {
    persample_set()
        .lock()
        .map(|g| g.contains(&(tif as usize)))
        .unwrap_or(false)
}

fn set_persample(tif: *const TiffHandle, enabled: bool) {
    if let Ok(mut g) = persample_set().lock() {
        if enabled {
            g.insert(tif as usize);
        } else {
            g.remove(&(tif as usize));
        }
    }
}

struct SyncFieldArrayPtr(*const CTiffFieldArray);
// SAFETY: Static `_TIFFGetExifFields` and `_TIFFGetGpsFields` point to immutable leaked tables.
unsafe impl Send for SyncFieldArrayPtr {}
// SAFETY: Static `_TIFFGetExifFields` and `_TIFFGetGpsFields` point to immutable leaked tables.
unsafe impl Sync for SyncFieldArrayPtr {}

static EXIF_FIELD_ARRAY: OnceLock<SyncFieldArrayPtr> = OnceLock::new();
static GPS_FIELD_ARRAY: OnceLock<SyncFieldArrayPtr> = OnceLock::new();

fn leaked_c_str(s: &str) -> *const c_char {
    let bytes: Vec<u8> = s.bytes().filter(|&b| b != 0).collect();
    let cstr = CString::new(bytes).unwrap_or_default();
    Box::leak(cstr.into_boxed_c_str()).as_ptr()
}

fn field_count_to_c(fc: FieldCount) -> i16 {
    match fc {
        FieldCount::Fixed(n) => i16::try_from(n).unwrap_or(i16::MAX),
        FieldCount::Variable16 | FieldCount::Custom => -1,
        FieldCount::Spp => -2,
        FieldCount::Variable32 => -3,
    }
}

fn descriptor_to_c_field(desc: &FieldDescriptor, name_ptr: *const c_char) -> CTiffField {
    CTiffField {
        field_tag: desc.tag,
        field_readcount: field_count_to_c(desc.read_count),
        field_writecount: field_count_to_c(desc.write_count),
        field_type: desc.field_type.as_u16() as c_int,
        field_anonymous: u32::from(desc.is_anonymous),
        set_get_field_type: desc.set_get_type as c_int,
        field_bit: desc.field_bit,
        field_oktochange: u8::from(desc.ok_to_change),
        field_passcount: u8::from(desc.pass_count),
        field_name: name_ptr,
        field_subfields: ptr::null_mut(),
    }
}

fn build_static_field_array(array_type: c_int, specs: &[FieldDescriptor]) -> SyncFieldArrayPtr {
    let fields: Vec<CTiffField> = specs
        .iter()
        .map(|desc| descriptor_to_c_field(desc, leaked_c_str(desc.name.as_ref())))
        .collect();
    let count = u32::try_from(fields.len()).unwrap_or(u32::MAX);
    let fields_ptr = Box::into_raw(fields.into_boxed_slice()) as *mut CTiffField;
    let arr = Box::new(CTiffFieldArray {
        array_type,
        allocated_size: count,
        count,
        fields: fields_ptr,
    });
    SyncFieldArrayPtr(Box::into_raw(arr))
}

fn emit_handle_error(handle: &TiffHandle, module: &str, err: &TiffError) {
    handle.emit_error(module, err);
}

fn emit_unknown_tag_error(handle: &TiffHandle, tag: u32) {
    let diag = Diagnostic::error(
        TAG_MODULE,
        "%s: Unknown tag %u (0x%x)",
        vec![
            DiagArg::Str("TIFF".to_owned()),
            DiagArg::U32(tag),
            DiagArg::U32(tag),
        ],
    );
    handle.emit_diag(&diag);
}

fn lookup_descriptor(
    handle: &TiffHandle,
    tif: *mut TiffHandle,
    tag: u32,
    dt: TiffDataType,
) -> Option<FieldDescriptor> {
    if let Some(reg_ptr) = handle::active_extender_registry(tif) {
        // SAFETY: `active_extender_registry` is non-null only while `handle::call_c_extender`
        // holds exclusive access to the active directory's `FieldRegistry` on the current thread.
        let reg = unsafe { &*reg_ptr };
        return reg.find_field(tag, dt).cloned();
    }
    let pipe_ref = handle.pipe.borrow();
    pipe_ref
        .as_ref()
        .and_then(|pipe| pipe.doc().find_field(tag, dt).cloned())
}

fn lookup_descriptor_by_name(
    handle: &TiffHandle,
    tif: *mut TiffHandle,
    name: &str,
) -> Option<FieldDescriptor> {
    if let Some(reg_ptr) = handle::active_extender_registry(tif) {
        // SAFETY: `active_extender_registry` is valid for the duration of the active extender hook.
        let reg = unsafe { &*reg_ptr };
        return reg.field_with_name(name).cloned();
    }
    let pipe_ref = handle.pipe.borrow();
    pipe_ref
        .as_ref()
        .and_then(|pipe| pipe.doc().field_with_name(name).cloned())
}

fn cache_descriptor(handle: &TiffHandle, desc: &FieldDescriptor) -> *const CTiffField {
    handle.field_cache.borrow_mut().get_or_insert(desc)
}

/// Returns a mutable pointer to `tif`'s `TIFFTagMethods` hook table.
///
/// # Safety
///
/// `tif` must be null or a valid pointer to a live [`TiffHandle`].
#[no_mangle]
pub unsafe extern "C" fn TIFFAccessTagMethods(tif: *mut TiffHandle) -> *mut CTiffTagMethods {
    ffi_guard_ptr(|| {
        // SAFETY: Caller passes null or a valid live `TiffHandle`.
        let Some(handle) = (unsafe { tif.as_ref() }) else {
            return ptr::null_mut();
        };
        handle.tag_methods.get()
    })
}

/// Unsets `tag` from the active TIFF directory, returning `1` on success or `0` on failure.
///
/// # Safety
///
/// `tif` must be null or a valid pointer to a live [`TiffHandle`].
#[no_mangle]
pub unsafe extern "C" fn TIFFUnsetField(tif: *mut TiffHandle, tag: u32) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Caller passes null or a valid live `TiffHandle`.
        let Some(handle) = (unsafe { tif.as_ref() }) else {
            return 0;
        };
        if tag == TIFFTAG_PERSAMPLE {
            set_persample(tif, false);
            handle.dir_arena.borrow_mut().clear();
            return 1;
        }
        let unset_ok = {
            let mut pipe_ref = handle.pipe.borrow_mut();
            let Some(pipe) = pipe_ref.as_mut() else {
                return 0;
            };
            pipe.unset_field(tag)
        };
        if unset_ok {
            handle.dir_arena.borrow_mut().clear();
            1
        } else {
            0
        }
    })
}

/// Returns the number of tags defined in `tif`'s active field registry.
///
/// # Safety
///
/// `tif` must be null or a valid pointer to a live [`TiffHandle`].
#[no_mangle]
pub unsafe extern "C" fn TIFFGetTagListCount(tif: *mut TiffHandle) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Caller passes null or a valid live `TiffHandle`.
        let Some(handle) = (unsafe { tif.as_ref() }) else {
            return 0;
        };
        let pipe_ref = handle.pipe.borrow();
        let Some(pipe) = pipe_ref.as_ref() else {
            return 0;
        };
        c_int::try_from(pipe.doc().tag_list_count()).unwrap_or(c_int::MAX)
    })
}

/// Returns the tag ID at `tag_index` in `tif`'s active tag list, or `(uint32_t)-1` if invalid.
///
/// # Safety
///
/// `tif` must be null or a valid pointer to a live [`TiffHandle`].
#[no_mangle]
pub unsafe extern "C" fn TIFFGetTagListEntry(tif: *mut TiffHandle, tag_index: c_int) -> u32 {
    ffi_guard_val(u32::MAX, || {
        // SAFETY: Caller passes null or a valid live `TiffHandle`.
        let Some(handle) = (unsafe { tif.as_ref() }) else {
            return u32::MAX;
        };
        if tag_index < 0 {
            return u32::MAX;
        }
        let pipe_ref = handle.pipe.borrow();
        let Some(pipe) = pipe_ref.as_ref() else {
            return u32::MAX;
        };
        pipe.doc()
            .tag_list_entry(tag_index as usize)
            .unwrap_or(u32::MAX)
    })
}

/// Merges `n` caller-supplied `TIFFFieldInfo` entries into `tif`.
///
/// Returns `0` on success or `-1` on error, matching upstream `_TIFFMergeFields` /
/// `TIFFMergeFieldInfo`.
///
/// # Safety
///
/// `tif` must be null or a valid [`TiffHandle`], and when `n > 0`, `info` must point to `n`
/// valid [`CTiffFieldInfo`] elements with NUL-terminated names.
#[no_mangle]
pub unsafe extern "C" fn TIFFMergeFieldInfo(
    tif: *mut TiffHandle,
    info: *const CTiffFieldInfo,
    n: u32,
) -> c_int {
    ffi_guard_neg1(|| {
        // SAFETY: Caller passes null or a valid live `TiffHandle`.
        let Some(handle) = (unsafe { tif.as_ref() }) else {
            return -1;
        };
        if n == 0 {
            return 0;
        }
        if info.is_null() {
            let err = TiffError::InvalidTagValue {
                tag: 0,
                message: "TIFFMergeFieldInfo: null info pointer with non-zero count".to_owned(),
            };
            emit_handle_error(handle, "TIFFMergeFieldInfo", &err);
            return -1;
        }
        // SAFETY: Caller promises `info` points to `n` valid `CTiffFieldInfo` entries.
        let raw_slice = unsafe { slice::from_raw_parts(info, n as usize) };
        let mut parsed: Vec<FieldInfo> = Vec::with_capacity(raw_slice.len());
        for entry in raw_slice {
            // SAFETY: Caller supplies valid `CTiffFieldInfo` descriptors with NUL-terminated names.
            match unsafe { entry.to_field_info() } {
                Ok(fi) => parsed.push(fi),
                Err(err) => {
                    emit_handle_error(handle, "TIFFMergeFieldInfo", &err);
                    return -1;
                }
            }
        }

        if let Some(reg_ptr) = handle::active_extender_registry(tif) {
            // SAFETY: Checked `active_extender_registry(tif)` first before borrowing `pipe`
            // so extender callbacks never encounter a conflicting `RefCell` borrow.
            let reg = unsafe { &mut *reg_ptr };
            if let Err(err) = reg.merge_field_info(&parsed) {
                emit_handle_error(handle, "TIFFMergeFieldInfo", &err);
                return -1;
            }
            handle.field_cache.borrow_mut().invalidate();
            return 0;
        }

        let merge_res = {
            let mut pipe_ref = handle.pipe.borrow_mut();
            let Some(pipe) = pipe_ref.as_mut() else {
                drop(pipe_ref);
                let err = TiffError::InvalidIfd("handle has no active document".to_owned());
                emit_handle_error(handle, "TIFFMergeFieldInfo", &err);
                return -1;
            };
            pipe.doc_mut().and_then(|doc| doc.merge_field_info(&parsed))
        };
        if let Err(err) = merge_res {
            emit_handle_error(handle, "TIFFMergeFieldInfo", &err);
            return -1;
        }
        handle.field_cache.borrow_mut().invalidate();
        0
    })
}

/// Installs a process-wide tag extender callback and returns the previous extender.
///
/// # Safety
///
/// `extender` must be `None` or a valid `extern "C"` function pointer compatible with
/// [`TIFFExtendProc`].
#[no_mangle]
pub unsafe extern "C" fn TIFFSetTagExtender(extender: TIFFExtendProc) -> TIFFExtendProc {
    ffi_guard_val(None, || handle::set_c_tag_extender(extender))
}

/// Searches `tif`'s field registry for `tag` optionally restricted to data type `dt`
/// (`TIFF_ANY == 0` matches any data type).
///
/// # Safety
///
/// `tif` must be null or a valid pointer to a live [`TiffHandle`].
#[no_mangle]
pub unsafe extern "C" fn TIFFFindField(
    tif: *mut TiffHandle,
    tag: u32,
    dt: c_int,
) -> *const CTiffField {
    ffi_guard_const_ptr(|| {
        // SAFETY: Caller passes null or a valid live `TiffHandle`.
        let Some(handle) = (unsafe { tif.as_ref() }) else {
            return ptr::null();
        };
        if dt < 0 {
            return ptr::null();
        }
        let parsed_dt = if dt == 0 {
            TiffDataType::Notype
        } else {
            let Some(parsed) = u16::try_from(dt).ok().and_then(TiffDataType::from_u16) else {
                return ptr::null();
            };
            parsed
        };
        let Some(desc) = lookup_descriptor(handle, tif, tag, parsed_dt) else {
            return ptr::null();
        };
        cache_descriptor(handle, &desc)
    })
}

/// Looks up `tag` in `tif`'s field registry, emitting a warning diagnostic if not found.
///
/// # Safety
///
/// `tif` must be null or a valid pointer to a live [`TiffHandle`].
#[no_mangle]
pub unsafe extern "C" fn TIFFFieldWithTag(tif: *mut TiffHandle, tag: u32) -> *const CTiffField {
    ffi_guard_const_ptr(|| {
        // SAFETY: Caller passes null or a valid live `TiffHandle`.
        let Some(handle) = (unsafe { tif.as_ref() }) else {
            return ptr::null();
        };
        if let Some(desc) = lookup_descriptor(handle, tif, tag, TiffDataType::Notype) {
            return cache_descriptor(handle, &desc);
        }
        handle.emit_diag(&Diagnostic::warning(
            "TIFFFieldWithTag",
            "Internal error, unknown tag 0x%x",
            vec![DiagArg::U32(tag)],
        ));
        ptr::null()
    })
}

/// Looks up `field_name` in `tif`'s field registry, emitting a warning diagnostic if not found.
///
/// # Safety
///
/// `tif` must be null or a valid live [`TiffHandle`]; `field_name` must be null or a valid
/// NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C" fn TIFFFieldWithName(
    tif: *mut TiffHandle,
    field_name: *const c_char,
) -> *const CTiffField {
    ffi_guard_const_ptr(|| {
        // SAFETY: Caller passes null or a valid live `TiffHandle`.
        let Some(handle) = (unsafe { tif.as_ref() }) else {
            return ptr::null();
        };
        if field_name.is_null() {
            return ptr::null();
        }
        // SAFETY: Caller supplies valid NUL-terminated `field_name` string.
        let name = unsafe { CStr::from_ptr(field_name) }.to_string_lossy();
        if let Some(desc) = lookup_descriptor_by_name(handle, tif, &name) {
            return cache_descriptor(handle, &desc);
        }
        handle.emit_diag(&Diagnostic::warning(
            "TIFFFieldWithName",
            "Internal error, unknown tag %s",
            vec![DiagArg::Str(name.into_owned())],
        ));
        ptr::null()
    })
}

/// Returns `fip->field_tag`, or `0` if `fip` is null.
///
/// # Safety
///
/// `fip` must be null or a valid pointer to a [`CTiffField`].
#[no_mangle]
pub unsafe extern "C" fn TIFFFieldTag(fip: *const CTiffField) -> u32 {
    ffi_guard_val(0, || {
        // SAFETY: Caller passes null or a valid `CTiffField`.
        unsafe { fip.as_ref() }.map_or(0, |f| f.field_tag)
    })
}

/// Returns `fip->field_name`, or null if `fip` is null.
///
/// # Safety
///
/// `fip` must be null or a valid pointer to a [`CTiffField`].
#[no_mangle]
pub unsafe extern "C" fn TIFFFieldName(fip: *const CTiffField) -> *const c_char {
    ffi_guard_const_ptr(|| {
        // SAFETY: Caller passes null or a valid `CTiffField`.
        unsafe { fip.as_ref() }.map_or(ptr::null(), |f| f.field_name)
    })
}

/// Returns `fip->field_type`, or `TIFF_NOTYPE (0)` if `fip` is null.
///
/// # Safety
///
/// `fip` must be null or a valid pointer to a [`CTiffField`].
#[no_mangle]
pub unsafe extern "C" fn TIFFFieldDataType(fip: *const CTiffField) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Caller passes null or a valid `CTiffField`.
        unsafe { fip.as_ref() }.map_or(0, |f| f.field_type)
    })
}

/// Returns `fip->field_passcount`, or `0` if `fip` is null.
///
/// # Safety
///
/// `fip` must be null or a valid pointer to a [`CTiffField`].
#[no_mangle]
pub unsafe extern "C" fn TIFFFieldPassCount(fip: *const CTiffField) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Caller passes null or a valid `CTiffField`.
        unsafe { fip.as_ref() }.map_or(0, |f| c_int::from(f.field_passcount))
    })
}

/// Returns `fip->field_readcount`, or `0` if `fip` is null.
///
/// # Safety
///
/// `fip` must be null or a valid pointer to a [`CTiffField`].
#[no_mangle]
pub unsafe extern "C" fn TIFFFieldReadCount(fip: *const CTiffField) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Caller passes null or a valid `CTiffField`.
        unsafe { fip.as_ref() }.map_or(0, |f| c_int::from(f.field_readcount))
    })
}

/// Returns `fip->field_writecount`, or `0` if `fip` is null.
///
/// # Safety
///
/// `fip` must be null or a valid pointer to a [`CTiffField`].
#[no_mangle]
pub unsafe extern "C" fn TIFFFieldWriteCount(fip: *const CTiffField) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Caller passes null or a valid `CTiffField`.
        unsafe { fip.as_ref() }.map_or(0, |f| c_int::from(f.field_writecount))
    })
}

/// Returns the byte size of one `TIFFSetField` / `TIFFGetField` element for `fip`.
///
/// # Safety
///
/// `fip` must be null or a valid pointer to a [`CTiffField`].
#[no_mangle]
pub unsafe extern "C" fn TIFFFieldSetGetSize(fip: *const CTiffField) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Caller passes null or a valid `CTiffField`.
        let Some(f) = (unsafe { fip.as_ref() }) else {
            return 0;
        };
        setget_sizes(f.set_get_field_type).0
    })
}

/// Returns the byte size of the count parameter passed to `TIFFSetField` / `TIFFGetField` for
/// `fip` (`0`, `2`, or `4`).
///
/// # Safety
///
/// `fip` must be null or a valid pointer to a [`CTiffField`].
#[no_mangle]
pub unsafe extern "C" fn TIFFFieldSetGetCountSize(fip: *const CTiffField) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Caller passes null or a valid `CTiffField`.
        let Some(f) = (unsafe { fip.as_ref() }) else {
            return 0;
        };
        setget_sizes(f.set_get_field_type).1
    })
}

/// Returns `fip->field_anonymous`, or `0` if `fip` is null.
///
/// # Safety
///
/// `fip` must be null or a valid pointer to a [`CTiffField`].
#[no_mangle]
pub unsafe extern "C" fn TIFFFieldIsAnonymous(fip: *const CTiffField) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Caller passes null or a valid `CTiffField`.
        unsafe { fip.as_ref() }.map_or(0, |f| c_int::try_from(f.field_anonymous).unwrap_or(1))
    })
}

/// Returns the byte width of TIFF data type `dt`, or `0` for `TIFF_NOTYPE` / unknown types.
#[no_mangle]
pub extern "C" fn TIFFDataWidth(dt: c_int) -> c_int {
    ffi_guard_int(|| {
        if dt <= 0 {
            return 0;
        }
        u16::try_from(dt)
            .ok()
            .and_then(TiffDataType::from_u16)
            .and_then(|d| c_int::try_from(d.data_width()).ok())
            .unwrap_or(0)
    })
}

/// Returns a static `TIFFFieldArray` containing all standard EXIF field definitions.
#[no_mangle]
pub extern "C" fn _TIFFGetExifFields() -> *const CTiffFieldArray {
    ffi_guard_const_ptr(|| {
        EXIF_FIELD_ARRAY
            .get_or_init(|| build_static_field_array(1, &exif_fields()))
            .0
    })
}

/// Returns a static `TIFFFieldArray` containing all standard GPS IFD field definitions.
#[no_mangle]
pub extern "C" fn _TIFFGetGpsFields() -> *const CTiffFieldArray {
    ffi_guard_const_ptr(|| {
        GPS_FIELD_ARRAY
            .get_or_init(|| build_static_field_array(2, &gps_fields()))
            .0
    })
}

fn decode_ne_vec<T, const W: usize>(raw_bytes: &[u8], from_ne: fn([u8; W]) -> T) -> Vec<T> {
    raw_bytes
        .chunks_exact(W)
        .map(|c| {
            let mut arr = [0_u8; W];
            arr.copy_from_slice(c);
            from_ne(arr)
        })
        .collect()
}

fn raw_ptr_to_tag_value(dt: TiffDataType, count: usize, data: *const c_void) -> Option<TagValue> {
    if count > 0 && data.is_null() {
        return None;
    }
    let byte_len = count.checked_mul(dt.data_width() as usize)?;
    let raw_bytes: &[u8] = if byte_len == 0 {
        &[]
    } else {
        // SAFETY: Caller promises `count` elements of `dt` (`byte_len` bytes) readable at `data`.
        unsafe { slice::from_raw_parts(data.cast::<u8>(), byte_len) }
    };
    let val = match dt {
        TiffDataType::Byte => TagValue::Byte(raw_bytes.to_vec()),
        TiffDataType::Ascii => TagValue::Ascii(raw_bytes.to_vec()),
        TiffDataType::Sbyte => TagValue::SByte(decode_ne_vec(raw_bytes, i8::from_ne_bytes)),
        TiffDataType::Undefined => TagValue::Undefined(raw_bytes.to_vec()),
        TiffDataType::Short => TagValue::Short(decode_ne_vec(raw_bytes, u16::from_ne_bytes)),
        TiffDataType::Sshort => TagValue::SShort(decode_ne_vec(raw_bytes, i16::from_ne_bytes)),
        TiffDataType::Long => TagValue::Long(decode_ne_vec(raw_bytes, u32::from_ne_bytes)),
        TiffDataType::Slong => TagValue::SLong(decode_ne_vec(raw_bytes, i32::from_ne_bytes)),
        TiffDataType::Ifd => TagValue::Ifd(decode_ne_vec(raw_bytes, u32::from_ne_bytes)),
        TiffDataType::Long8 => TagValue::Long8(decode_ne_vec(raw_bytes, u64::from_ne_bytes)),
        TiffDataType::Slong8 => TagValue::SLong8(decode_ne_vec(raw_bytes, i64::from_ne_bytes)),
        TiffDataType::Ifd8 => TagValue::Ifd8(decode_ne_vec(raw_bytes, u64::from_ne_bytes)),
        TiffDataType::Rational => TagValue::Rational(
            decode_ne_vec(raw_bytes, u32::from_ne_bytes)
                .chunks_exact(2)
                .map(|c| (c[0], c[1]))
                .collect(),
        ),
        TiffDataType::Srational => TagValue::SRational(
            decode_ne_vec(raw_bytes, i32::from_ne_bytes)
                .chunks_exact(2)
                .map(|c| (c[0], c[1]))
                .collect(),
        ),
        TiffDataType::Float => TagValue::Float(decode_ne_vec(raw_bytes, f32::from_ne_bytes)),
        TiffDataType::Double => TagValue::Double(decode_ne_vec(raw_bytes, f64::from_ne_bytes)),
        TiffDataType::Notype => return None,
    };
    Some(val)
}

/// Rewrites an already-written directory entry in place or appends updated out-of-line data.
///
/// # Safety
///
/// `tif` must be null or a valid [`TiffHandle`], and `data` must point to `count` elements of
/// `in_datatype` when `count > 0`.
#[no_mangle]
pub unsafe extern "C" fn _TIFFRewriteField(
    tif: *mut TiffHandle,
    tag: u16,
    in_datatype: c_int,
    count: isize,
    data: *mut c_void,
) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Caller passes null or a valid live `TiffHandle`.
        let Some(handle) = (unsafe { tif.as_ref() }) else {
            return 0;
        };
        if count < 0 || in_datatype <= 0 {
            let err = TiffError::InvalidTagValue {
                tag: u32::from(tag),
                message: "invalid count or data type for _TIFFRewriteField".to_owned(),
            };
            emit_handle_error(handle, "_TIFFRewriteField", &err);
            return 0;
        }
        let Some(dt) = u16::try_from(in_datatype)
            .ok()
            .and_then(TiffDataType::from_u16)
        else {
            let err = TiffError::InvalidTagValue {
                tag: u32::from(tag),
                message: format!("unknown TIFFDataType {in_datatype}"),
            };
            emit_handle_error(handle, "_TIFFRewriteField", &err);
            return 0;
        };
        let Some(val) = raw_ptr_to_tag_value(dt, count as usize, data) else {
            let err = TiffError::InvalidTagValue {
                tag: u32::from(tag),
                message: "null or oversized payload in _TIFFRewriteField".to_owned(),
            };
            emit_handle_error(handle, "_TIFFRewriteField", &err);
            return 0;
        };
        let res = {
            let mut pipe_ref = handle.pipe.borrow_mut();
            let Some(pipe) = pipe_ref.as_mut() else {
                drop(pipe_ref);
                let err = TiffError::InvalidIfd("handle has no active document".to_owned());
                emit_handle_error(handle, "_TIFFRewriteField", &err);
                return 0;
            };
            pipe.doc_mut()
                .and_then(|doc| doc.rewrite_field(u32::from(tag), val))
        };
        match res {
            Ok(()) => 1,
            Err(err) => {
                emit_handle_error(handle, "_TIFFRewriteField", &err);
                0
            }
        }
    })
}

fn elem_kind_from_setget(sg: SetGetFieldType) -> c_int {
    use SetGetFieldType as S;
    match sg {
        S::Ascii | S::C0Ascii | S::C16Ascii | S::C32Ascii => LRS_ELEM_ASCII,
        S::Uint8 | S::C0Uint8 | S::C16Uint8 | S::C32Uint8 => LRS_ELEM_U8,
        S::Sint8 | S::C0Sint8 | S::C16Sint8 | S::C32Sint8 => LRS_ELEM_I8,
        S::Uint16 | S::Uint16Pair | S::C0Uint16 | S::C16Uint16 | S::C32Uint16 => LRS_ELEM_U16,
        S::Sint16 | S::C0Sint16 | S::C16Sint16 | S::C32Sint16 => LRS_ELEM_I16,
        S::Uint32 | S::C0Uint32 | S::C16Uint32 | S::C32Uint32 => LRS_ELEM_U32,
        S::Sint32 | S::Int | S::C0Sint32 | S::C16Sint32 | S::C32Sint32 => LRS_ELEM_I32,
        S::Uint64 | S::Ifd8 | S::C0Uint64 | S::C0Ifd8 | S::C16Uint64 | S::C16Ifd8 | S::C32Uint64
        | S::C32Ifd8 => LRS_ELEM_U64,
        S::Sint64 | S::C0Sint64 | S::C16Sint64 | S::C32Sint64 => LRS_ELEM_I64,
        S::Float | S::C0Float | S::C16Float | S::C32Float => LRS_ELEM_FLOAT,
        S::Double | S::C0Double | S::C16Double | S::C32Double => LRS_ELEM_DOUBLE,
        S::Undefined | S::Other => LRS_ELEM_NONE,
    }
}

fn dir_bps_spp_extra(handle: &TiffHandle) -> (u16, u16, u16, u16) {
    let pipe_ref = handle.pipe.borrow();
    let pipe = pipe_ref.as_ref().expect("active pipe checked by caller");
    let bps = pipe
        .get_field_defaulted(TIFFTAG_BITSPERSAMPLE)
        .and_then(|v| extract_first_u64(&v))
        .unwrap_or(1) as u16;
    let spp = pipe
        .get_field_defaulted(TIFFTAG_SAMPLESPERPIXEL)
        .and_then(|v| extract_first_u64(&v))
        .unwrap_or(1) as u16;
    let extra = pipe
        .get_field_defaulted(TIFFTAG_EXTRASAMPLES)
        .map_or(0, |v| u16::try_from(v.len()).unwrap_or(u16::MAX));
    let photo = pipe
        .get_field_defaulted(TIFFTAG_PHOTOMETRIC)
        .and_then(|v| extract_first_u64(&v))
        .unwrap_or(u64::from(PHOTOMETRIC_PALETTE)) as u16;
    (bps, spp, extra, photo)
}

fn classify_descriptor(
    handle: &TiffHandle,
    tag: u32,
    desc: &FieldDescriptor,
) -> Result<LibtiffRsFieldPlan, TiffError> {
    use SetGetFieldType as S;
    let (bps, spp, extra, _photo) = dir_bps_spp_extra(handle);
    match tag {
        TIFFTAG_COLORMAP => {
            if bps == 0 || bps >= 32 {
                return Err(TiffError::InvalidTagValue {
                    tag,
                    message: format!("invalid BitsPerSample {bps} for ColorMap"),
                });
            }
            return Ok(LibtiffRsFieldPlan {
                kind: LRS_ARG_COLORMAP,
                expected_count: 1_u32 << bps,
                elem_kind: LRS_ELEM_U16,
            });
        }
        TIFFTAG_TRANSFERFUNCTION => {
            if bps == 0 || bps >= 32 {
                return Err(TiffError::InvalidTagValue {
                    tag,
                    message: format!("invalid BitsPerSample {bps} for TransferFunction"),
                });
            }
            let num_tables = if spp.saturating_sub(extra) > 1 { 3 } else { 1 };
            return Ok(LibtiffRsFieldPlan {
                kind: LRS_ARG_TRANSFERFUNC,
                expected_count: 1_u32 << bps,
                elem_kind: num_tables,
            });
        }
        TIFFTAG_INKNAMES => {
            return Ok(LibtiffRsFieldPlan {
                kind: LRS_ARG_INKNAMES,
                expected_count: 0,
                elem_kind: LRS_ELEM_ASCII,
            });
        }
        TIFFTAG_STRIPOFFSETS
        | TIFFTAG_STRIPBYTECOUNTS
        | TIFFTAG_TILEOFFSETS
        | TIFFTAG_TILEBYTECOUNTS => {
            return Err(TiffError::InvalidTagValue {
                tag,
                message: format!("cannot modify read-only strile tag {tag}"),
            });
        }
        TIFFTAG_SMINSAMPLEVALUE | TIFFTAG_SMAXSAMPLEVALUE => {
            let ps = is_persample(handle);
            return Ok(LibtiffRsFieldPlan {
                kind: if ps {
                    LRS_ARG_SAMPLE_EXTREME_ARRAY
                } else {
                    LRS_ARG_SAMPLE_EXTREME_SCALAR
                },
                expected_count: u32::from(spp.max(1)),
                elem_kind: LRS_ELEM_DOUBLE,
            });
        }
        _ => {}
    }

    let elem_kind = elem_kind_from_setget(desc.set_get_type);
    let fixed_len = match desc.read_count {
        FieldCount::Fixed(n) if n > 0 => u32::from(n),
        FieldCount::Spp => u32::from(spp.max(1)),
        _ => 0,
    };

    let plan = match desc.set_get_type {
        S::Uint8 => LibtiffRsFieldPlan {
            kind: LRS_ARG_U8,
            expected_count: 1,
            elem_kind,
        },
        S::Sint8 => LibtiffRsFieldPlan {
            kind: LRS_ARG_I8,
            expected_count: 1,
            elem_kind,
        },
        S::Uint16 => LibtiffRsFieldPlan {
            kind: LRS_ARG_U16,
            expected_count: 1,
            elem_kind,
        },
        S::Sint16 => LibtiffRsFieldPlan {
            kind: LRS_ARG_I16,
            expected_count: 1,
            elem_kind,
        },
        S::Uint32 => LibtiffRsFieldPlan {
            kind: LRS_ARG_U32,
            expected_count: 1,
            elem_kind,
        },
        S::Sint32 | S::Int => LibtiffRsFieldPlan {
            kind: LRS_ARG_I32,
            expected_count: 1,
            elem_kind,
        },
        S::Uint64 | S::Ifd8 => LibtiffRsFieldPlan {
            kind: LRS_ARG_U64,
            expected_count: 1,
            elem_kind,
        },
        S::Sint64 => LibtiffRsFieldPlan {
            kind: LRS_ARG_I64,
            expected_count: 1,
            elem_kind,
        },
        S::Float => LibtiffRsFieldPlan {
            kind: LRS_ARG_FLOAT,
            expected_count: 1,
            elem_kind,
        },
        S::Double => LibtiffRsFieldPlan {
            kind: LRS_ARG_DOUBLE,
            expected_count: 1,
            elem_kind,
        },
        S::Ascii | S::C0Ascii => LibtiffRsFieldPlan {
            kind: LRS_ARG_ASCII,
            expected_count: 1,
            elem_kind,
        },
        S::Uint16Pair => LibtiffRsFieldPlan {
            kind: LRS_ARG_U16_PAIR,
            expected_count: 2,
            elem_kind: LRS_ELEM_U16,
        },
        S::C0Uint8
        | S::C0Sint8
        | S::C0Uint16
        | S::C0Sint16
        | S::C0Uint32
        | S::C0Sint32
        | S::C0Uint64
        | S::C0Sint64
        | S::C0Float
        | S::C0Double
        | S::C0Ifd8 => LibtiffRsFieldPlan {
            kind: LRS_ARG_C0_ARRAY,
            expected_count: fixed_len,
            elem_kind,
        },
        S::C16Ascii
        | S::C16Uint8
        | S::C16Sint8
        | S::C16Uint16
        | S::C16Sint16
        | S::C16Uint32
        | S::C16Sint32
        | S::C16Uint64
        | S::C16Sint64
        | S::C16Float
        | S::C16Double
        | S::C16Ifd8 => LibtiffRsFieldPlan {
            kind: LRS_ARG_C16_ARRAY,
            expected_count: 0,
            elem_kind,
        },
        S::C32Ascii
        | S::C32Uint8
        | S::C32Sint8
        | S::C32Uint16
        | S::C32Sint16
        | S::C32Uint32
        | S::C32Sint32
        | S::C32Uint64
        | S::C32Sint64
        | S::C32Float
        | S::C32Double
        | S::C32Ifd8 => LibtiffRsFieldPlan {
            kind: LRS_ARG_C32_ARRAY,
            expected_count: 0,
            elem_kind,
        },
        S::Undefined | S::Other => {
            return Err(TiffError::InvalidTagValue {
                tag,
                message: format!("unsupported variadic convention for tag {tag}"),
            });
        }
    };
    Ok(plan)
}

/// Computes the C `va_list` plan for `TIFFSetField`, checking tag registration before `va_arg` runs.
///
/// # Safety
///
/// `tif` must be null or a valid [`TiffHandle`], and `out_plan` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn libtiff_rs_plan_set_field(
    tif: *mut TiffHandle,
    tag: u32,
    out_plan: *mut LibtiffRsFieldPlan,
) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Caller passes null or a valid live `TiffHandle`.
        let Some(handle) = (unsafe { tif.as_ref() }) else {
            return 0;
        };
        if out_plan.is_null() || handle.pipe.borrow().is_none() {
            return 0;
        }
        let special = match tag {
            TIFFTAG_PERSAMPLE => Some(LibtiffRsFieldPlan {
                kind: LRS_ARG_PERSAMPLE,
                expected_count: 1,
                elem_kind: LRS_ELEM_I32,
            }),
            TIFFTAG_MATTEING => Some(LibtiffRsFieldPlan {
                kind: LRS_ARG_MATTEING,
                expected_count: 1,
                elem_kind: LRS_ELEM_U16,
            }),
            TIFFTAG_DATATYPE => Some(LibtiffRsFieldPlan {
                kind: LRS_ARG_DATATYPE,
                expected_count: 1,
                elem_kind: LRS_ELEM_U16,
            }),
            TIFFTAG_DOTRANGE => Some(LibtiffRsFieldPlan {
                kind: LRS_ARG_U16_PAIR,
                expected_count: 2,
                elem_kind: LRS_ELEM_U16,
            }),
            _ => None,
        };
        if let Some(plan) = special {
            // SAFETY: Checked `out_plan` non-null above.
            unsafe { *out_plan = plan };
            return 1;
        }
        let Some(desc) = lookup_descriptor(handle, tif, tag, TiffDataType::Notype) else {
            emit_unknown_tag_error(handle, tag);
            return 0;
        };
        match classify_descriptor(handle, tag, &desc) {
            Ok(plan) => {
                // SAFETY: Checked `out_plan` non-null above.
                unsafe { *out_plan = plan };
                1
            }
            Err(err) => {
                emit_handle_error(handle, TAG_MODULE, &err);
                0
            }
        }
    })
}

fn double_to_rational(val: f64) -> Option<(u32, u32)> {
    if !val.is_finite() || val < 0.0 || val > f64::from(u32::MAX) {
        return None;
    }
    if val == 0.0 {
        return Some((0, 1));
    }
    if val.fract() == 0.0 {
        return Some((val as u32, 1));
    }
    const MAX_DEN: u64 = 1_000_000;
    let (mut num0, mut den0, mut num1, mut den1) = (0_u64, 1_u64, 1_u64, 0_u64);
    let mut x = val;
    for _ in 0..32 {
        let a = x.floor() as u64;
        let next_num = a.saturating_mul(num1).saturating_add(num0);
        let next_den = a.saturating_mul(den1).saturating_add(den0);
        if next_num > u64::from(u32::MAX) || next_den > MAX_DEN || next_den == 0 {
            break;
        }
        num0 = num1;
        den0 = den1;
        num1 = next_num;
        den1 = next_den;
        let frac = x - (a as f64);
        if frac.abs() < 1e-12 {
            break;
        }
        x = 1.0 / frac;
    }
    Some((num1 as u32, den1 as u32))
}

fn double_to_srational(val: f64) -> Option<(i32, i32)> {
    let neg = val < 0.0;
    let (num, den) = double_to_rational(val.abs())?;
    let max_i32 = i32::MAX as u32;
    if num > max_i32 || den > max_i32 {
        return None;
    }
    let snum = if neg { -(num as i32) } else { num as i32 };
    Some((snum, den as i32))
}

fn f64s_to_tag_value(dt: TiffDataType, vals: &[f64], float_fallback: bool) -> TagValue {
    match dt {
        TiffDataType::Rational => {
            if let Some(pairs) = vals.iter().map(|&d| double_to_rational(d)).collect() {
                return TagValue::Rational(pairs);
            }
        }
        TiffDataType::Srational => {
            if let Some(pairs) = vals.iter().map(|&d| double_to_srational(d)).collect() {
                return TagValue::SRational(pairs);
            }
        }
        TiffDataType::Float => return TagValue::Float(vals.iter().map(|&d| d as f32).collect()),
        _ => {}
    }
    if float_fallback {
        TagValue::Float(vals.iter().map(|&d| d as f32).collect())
    } else {
        TagValue::Double(vals.to_vec())
    }
}

fn build_u64_tag_value(desc: &FieldDescriptor, v: u64) -> TiffResult<TagValue> {
    let tag = desc.tag;
    let err_over = |ty: &str| TiffError::InvalidTagValue {
        tag,
        message: format!("value {v} overflows {ty}"),
    };
    let val = match (desc.field_type, desc.set_get_type) {
        (TiffDataType::Byte, _) | (_, SetGetFieldType::Uint8) => {
            TagValue::Byte(vec![u8::try_from(v).map_err(|_| err_over("uint8"))?])
        }
        (TiffDataType::Short, _) | (_, SetGetFieldType::Uint16) => {
            TagValue::Short(vec![u16::try_from(v).map_err(|_| err_over("uint16"))?])
        }
        (TiffDataType::Ifd, _) => {
            TagValue::Ifd(vec![u32::try_from(v).map_err(|_| err_over("IFD32"))?])
        }
        (TiffDataType::Long, _) | (_, SetGetFieldType::Uint32) => {
            TagValue::Long(vec![u32::try_from(v).map_err(|_| err_over("uint32"))?])
        }
        _ => TagValue::Ifd8(vec![v]),
    };
    Ok(val)
}

fn build_i64_tag_value(desc: &FieldDescriptor, v: i64) -> TiffResult<TagValue> {
    let tag = desc.tag;
    let err_over = |ty: &str| TiffError::InvalidTagValue {
        tag,
        message: format!("value {v} overflows {ty}"),
    };
    let val = match (desc.field_type, desc.set_get_type) {
        (TiffDataType::Sbyte, _) | (_, SetGetFieldType::Sint8) => {
            TagValue::SByte(vec![i8::try_from(v).map_err(|_| err_over("sint8"))?])
        }
        (TiffDataType::Sshort, _) | (_, SetGetFieldType::Sint16) => {
            TagValue::SShort(vec![i16::try_from(v).map_err(|_| err_over("sint16"))?])
        }
        (TiffDataType::Slong8, _) | (_, SetGetFieldType::Sint64) => TagValue::SLong8(vec![v]),
        _ => TagValue::SLong(vec![i32::try_from(v).map_err(|_| err_over("sint32"))?]),
    };
    Ok(val)
}

fn apply_set_value(handle: &TiffHandle, tag: u32, val: TagValue) -> c_int {
    let res = {
        let mut pipe_ref = handle.pipe.borrow_mut();
        pipe_ref
            .as_mut()
            .expect("active pipe checked by caller")
            .set_field(tag, val)
    };
    match res {
        Ok(()) => {
            handle.dir_arena.borrow_mut().clear();
            1
        }
        Err(err) => {
            emit_handle_error(handle, TAG_MODULE, &err);
            0
        }
    }
}

fn extract_first_u64(val: &TagValue) -> Option<u64> {
    match val {
        TagValue::Byte(v) | TagValue::Undefined(v) => v.first().map(|&x| u64::from(x)),
        TagValue::SByte(v) => v.first().map(|&x| (x as i64) as u64),
        TagValue::Short(v) => v.first().map(|&x| u64::from(x)),
        TagValue::SShort(v) => v.first().map(|&x| (x as i64) as u64),
        TagValue::Long(v) | TagValue::Ifd(v) => v.first().map(|&x| u64::from(x)),
        TagValue::SLong(v) => v.first().map(|&x| (x as i64) as u64),
        TagValue::Long8(v) | TagValue::Ifd8(v) => v.first().copied(),
        TagValue::SLong8(v) => v.first().map(|&x| x as u64),
        _ => None,
    }
}

fn extract_first_i64(val: &TagValue) -> Option<i64> {
    extract_first_u64(val).map(|v| v as i64)
}

fn extract_f64_vec(val: &TagValue) -> Option<Vec<f64>> {
    let out = match val {
        TagValue::Float(v) => v.iter().map(|&x| f64::from(x)).collect(),
        TagValue::Double(v) => v.clone(),
        TagValue::Rational(v) => v
            .iter()
            .map(|&(n, d)| if d == 0 { 0.0 } else { f64::from(n) / f64::from(d) })
            .collect(),
        TagValue::SRational(v) => v
            .iter()
            .map(|&(n, d)| if d == 0 { 0.0 } else { f64::from(n) / f64::from(d) })
            .collect(),
        _ => return None,
    };
    Some(out)
}

fn read_tag_value(handle: &TiffHandle, tag: u32, defaulted: bool) -> Option<TagValue> {
    let pipe_ref = handle.pipe.borrow();
    let pipe = pipe_ref.as_ref()?;
    if defaulted {
        pipe.get_field_defaulted(tag).map(Cow::into_owned)
    } else {
        pipe.get_field(tag).map(Cow::into_owned)
    }
}

fn c_array_to_tag_value(
    desc: &FieldDescriptor,
    elem_kind: c_int,
    count: usize,
    ptr: *const c_void,
) -> TiffResult<TagValue> {
    if count > 0 && ptr.is_null() {
        return Err(TiffError::InvalidTagValue {
            tag: desc.tag,
            message: "null array pointer with non-zero count".to_owned(),
        });
    }
    if elem_kind == LRS_ELEM_ASCII {
        let mut bytes = if count == 0 {
            Vec::new()
        } else {
            // SAFETY: Caller guarantees `count` readable bytes at `ptr`.
            unsafe { slice::from_raw_parts(ptr.cast::<u8>(), count) }.to_vec()
        };
        if !bytes.ends_with(&[0]) {
            bytes.push(0);
        }
        return Ok(TagValue::Ascii(bytes));
    }
    if elem_kind == LRS_ELEM_FLOAT {
        let floats = if count == 0 {
            &[]
        } else {
            // SAFETY: Caller supplies `count` `f32` elements at `ptr`.
            unsafe { slice::from_raw_parts(ptr.cast::<f32>(), count) }
        };
        let doubles: Vec<f64> = floats.iter().map(|&f| f64::from(f)).collect();
        return Ok(f64s_to_tag_value(desc.field_type, &doubles, true));
    }
    if elem_kind == LRS_ELEM_DOUBLE {
        let doubles = if count == 0 {
            &[]
        } else {
            // SAFETY: Caller supplies `count` `f64` elements at `ptr`.
            unsafe { slice::from_raw_parts(ptr.cast::<f64>(), count) }
        };
        return Ok(f64s_to_tag_value(desc.field_type, doubles, false));
    }

    let dt = match elem_kind {
        LRS_ELEM_U8 if desc.field_type == TiffDataType::Byte => TiffDataType::Byte,
        LRS_ELEM_U8 => TiffDataType::Undefined,
        LRS_ELEM_I8 => TiffDataType::Sbyte,
        LRS_ELEM_U16 => TiffDataType::Short,
        LRS_ELEM_I16 => TiffDataType::Sshort,
        LRS_ELEM_U32 if desc.field_type == TiffDataType::Ifd => TiffDataType::Ifd,
        LRS_ELEM_U32 => TiffDataType::Long,
        LRS_ELEM_I32 => TiffDataType::Slong,
        LRS_ELEM_U64 if desc.field_type == TiffDataType::Ifd8 || desc.tag == TIFFTAG_SUBIFD => {
            TiffDataType::Ifd8
        }
        LRS_ELEM_U64 => TiffDataType::Long8,
        LRS_ELEM_I64 => TiffDataType::Slong8,
        _ => {
            return Err(TiffError::InvalidTagValue {
                tag: desc.tag,
                message: format!("unsupported array element type for tag {}", desc.tag),
            });
        }
    };
    raw_ptr_to_tag_value(dt, count, ptr).ok_or_else(|| TiffError::InvalidTagValue {
        tag: desc.tag,
        message: "invalid array buffer".to_owned(),
    })
}

fn alloc_bytes_or_null(
    arena: &mut handle::DirScratchArena,
    elem_count: usize,
    elem_ptr: *const u8,
    byte_len: usize,
    align: usize,
) -> Option<(u32, *const c_void)> {
    let cnt = u32::try_from(elem_count).ok()?;
    if elem_count == 0 {
        return Some((0, ptr::null()));
    }
    let dst = arena.alloc_raw(byte_len, align);
    // SAFETY: Caller supplies `byte_len` readable bytes at `elem_ptr`, and `alloc_raw` returns
    // `byte_len` writable bytes aligned to `align.min(16)`.
    unsafe { ptr::copy_nonoverlapping(elem_ptr, dst, byte_len) };
    Some((cnt, dst.cast::<c_void>()))
}

fn alloc_slice_or_null<T: Copy>(
    arena: &mut handle::DirScratchArena,
    slice: &[T],
) -> Option<(u32, *const c_void)> {
    alloc_bytes_or_null(
        arena,
        slice.len(),
        slice.as_ptr().cast::<u8>(),
        std::mem::size_of_val(slice),
        std::mem::align_of::<T>(),
    )
}

fn tag_value_into_arena(
    arena: &mut handle::DirScratchArena,
    tv: &TagValue,
    elem_kind: c_int,
) -> Option<(u32, *const c_void)> {
    match (elem_kind, tv) {
        (LRS_ELEM_ASCII, TagValue::Ascii(b) | TagValue::Byte(b) | TagValue::Undefined(b)) => {
            let mut bytes = b.clone();
            if !bytes.ends_with(&[0]) {
                bytes.push(0);
            }
            alloc_slice_or_null(arena, &bytes)
        }
        (LRS_ELEM_U8, TagValue::Byte(v) | TagValue::Undefined(v) | TagValue::Ascii(v)) => {
            alloc_slice_or_null(arena, v)
        }
        (LRS_ELEM_I8, TagValue::SByte(v)) => alloc_slice_or_null(arena, v),
        (LRS_ELEM_U16, TagValue::Short(v)) => alloc_slice_or_null(arena, v),
        (LRS_ELEM_U16, TagValue::Byte(v)) => {
            let u16s: Vec<u16> = v.iter().map(|&b| u16::from(b)).collect();
            alloc_slice_or_null(arena, &u16s)
        }
        (LRS_ELEM_I16, TagValue::SShort(v)) => alloc_slice_or_null(arena, v),
        (LRS_ELEM_U32, TagValue::Long(v) | TagValue::Ifd(v)) => alloc_slice_or_null(arena, v),
        (LRS_ELEM_I32, TagValue::SLong(v)) => alloc_slice_or_null(arena, v),
        (LRS_ELEM_U64, TagValue::Long8(v) | TagValue::Ifd8(v)) => alloc_slice_or_null(arena, v),
        (LRS_ELEM_U64, TagValue::Long(v) | TagValue::Ifd(v)) => {
            let u64s: Vec<u64> = v.iter().map(|&x| u64::from(x)).collect();
            alloc_slice_or_null(arena, &u64s)
        }
        (LRS_ELEM_I64, TagValue::SLong8(v)) => alloc_slice_or_null(arena, v),
        (LRS_ELEM_FLOAT, _) => {
            let floats: Vec<f32> = extract_f64_vec(tv)?.into_iter().map(|x| x as f32).collect();
            alloc_slice_or_null(arena, &floats)
        }
        (LRS_ELEM_DOUBLE, _) => {
            let doubles = extract_f64_vec(tv)?;
            alloc_slice_or_null(arena, &doubles)
        }
        _ => None,
    }
}

fn tag_value_to_u64s(tv: &TagValue) -> Option<Vec<u64>> {
    match tv {
        TagValue::Long8(v) | TagValue::Ifd8(v) => Some(v.clone()),
        TagValue::Long(v) | TagValue::Ifd(v) => Some(v.iter().map(|&x| u64::from(x)).collect()),
        TagValue::Short(v) => Some(v.iter().map(|&x| u64::from(x)).collect()),
        _ => None,
    }
}

fn load_strile_vec(handle: &TiffHandle, tag: u32) -> TiffResult<Option<Vec<u64>>> {
    let mut pipe_ref = handle.pipe.borrow_mut();
    let pipe = pipe_ref.as_mut().expect("active pipe checked by caller");
    let is_offset = matches!(tag, TIFFTAG_STRIPOFFSETS | TIFFTAG_TILEOFFSETS);
    let is_tile_tag = matches!(tag, TIFFTAG_TILEOFFSETS | TIFFTAG_TILEBYTECOUNTS);
    if is_tile_tag != pipe.doc().current_dir().is_tiled() {
        return Ok(None);
    }
    if let Some(tv) = pipe.get_field(tag) {
        return Ok(tag_value_to_u64s(&tv));
    }
    let doc = pipe.doc_mut()?;
    let count_opt = if is_offset {
        doc.current_dir().strile_offsets_loc().map(|l| l.count)
    } else {
        doc.current_dir().strile_bytecounts_loc().map(|l| l.count)
    };
    let Some(total) = count_opt else {
        return Ok(None);
    };
    let total_u32 = u32::try_from(total)
        .map_err(|_| TiffError::InvalidIfd("strile count overflow".into()))?;
    if total_u32 == 0 {
        return Ok(Some(Vec::new()));
    }
    if is_offset {
        let _ = doc.get_strile_offset_with_err(0)?;
    } else {
        let _ = doc.get_strile_byte_count_with_err(0)?;
    }
    if let Some(tv) = doc.get_field(tag) {
        return Ok(tag_value_to_u64s(&tv));
    }
    let mut vec = Vec::with_capacity(total_u32 as usize);
    for i in 0..total_u32 {
        let val = if is_offset {
            doc.get_strile_offset_with_err(i)?
        } else {
            doc.get_strile_byte_count_with_err(i)?
        };
        vec.push(val);
    }
    Ok(Some(vec))
}

fn set_inknames_impl(handle: &TiffHandle, len: u32, s: *const c_char) -> c_int {
    if len == 0 || s.is_null() {
        let err = TiffError::InvalidTagValue {
            tag: TIFFTAG_INKNAMES,
            message: "invalid empty or null InkNames".to_owned(),
        };
        emit_handle_error(handle, TAG_MODULE, &err);
        return 0;
    }
    // SAFETY: Caller supplies `len` valid bytes at `s`.
    let bytes = unsafe { slice::from_raw_parts(s.cast::<u8>(), len as usize) };
    if !bytes.ends_with(&[0]) {
        let err = TiffError::InvalidTagValue {
            tag: TIFFTAG_INKNAMES,
            message: "Invalid InkNames value; no NUL at given buffer end".to_owned(),
        };
        emit_handle_error(handle, TAG_MODULE, &err);
        return 0;
    }
    let n_inks = u16::try_from(bytes.iter().filter(|&&b| b == 0).count()).unwrap_or(u16::MAX);
    let ok = apply_set_value(handle, TIFFTAG_INKNAMES, TagValue::Ascii(bytes.to_vec()));
    if ok != 0 {
        let need_num = handle
            .pipe
            .borrow()
            .as_ref()
            .is_some_and(|p| p.get_field(TIFFTAG_NUMBEROFINKS).is_none());
        if need_num {
            let _ = apply_set_value(handle, TIFFTAG_NUMBEROFINKS, TagValue::Short(vec![n_inks]));
        }
    }
    ok
}

fn set_colormap_impl(handle: &TiffHandle, arg: &LibtiffRsArgValue) -> c_int {
    if arg.p0.is_null() || arg.p1.is_null() || arg.p2.is_null() || arg.count == 0 {
        let err = TiffError::InvalidTagValue {
            tag: TIFFTAG_COLORMAP,
            message: "null or empty ColorMap pointer".to_owned(),
        };
        emit_handle_error(handle, TAG_MODULE, &err);
        return 0;
    }
    let n = arg.count as usize;
    // SAFETY: Caller passes 3 LUT arrays of `arg.count = 1 << BitsPerSample` `u16`s.
    let (rs, gs, bs) = unsafe {
        (
            slice::from_raw_parts(arg.p0.cast::<u16>(), n),
            slice::from_raw_parts(arg.p1.cast::<u16>(), n),
            slice::from_raw_parts(arg.p2.cast::<u16>(), n),
        )
    };
    let mut combined = Vec::with_capacity(n.saturating_mul(3));
    combined.extend_from_slice(rs);
    combined.extend_from_slice(gs);
    combined.extend_from_slice(bs);
    apply_set_value(handle, TIFFTAG_COLORMAP, TagValue::Short(combined))
}

fn set_transferfunc_impl(handle: &TiffHandle, arg: &LibtiffRsArgValue) -> c_int {
    if arg.p0.is_null() || arg.count == 0 {
        let err = TiffError::InvalidTagValue {
            tag: TIFFTAG_TRANSFERFUNCTION,
            message: "null or empty TransferFunction array".to_owned(),
        };
        emit_handle_error(handle, TAG_MODULE, &err);
        return 0;
    }
    let n = arg.count as usize;
    let num_tables = arg.elem_kind;
    let mut combined = Vec::with_capacity(n.saturating_mul(if num_tables == 3 { 3 } else { 1 }));
    // SAFETY: Caller passes `n` `u16` elements for `p0`.
    combined.extend_from_slice(unsafe { slice::from_raw_parts(arg.p0.cast::<u16>(), n) });
    if num_tables == 3 {
        if arg.p1.is_null() || arg.p2.is_null() {
            let err = TiffError::InvalidTagValue {
                tag: TIFFTAG_TRANSFERFUNCTION,
                message: "null TransferFunction channel pointer".to_owned(),
            };
            emit_handle_error(handle, TAG_MODULE, &err);
            return 0;
        }
        // SAFETY: Caller passes `n` `u16` elements for `p1` and `p2`.
        unsafe {
            combined.extend_from_slice(slice::from_raw_parts(arg.p1.cast::<u16>(), n));
            combined.extend_from_slice(slice::from_raw_parts(arg.p2.cast::<u16>(), n));
        }
    }
    apply_set_value(handle, TIFFTAG_TRANSFERFUNCTION, TagValue::Short(combined))
}

/// Applies the unpacked `TIFFSetField` payload built by `c_shim/variadic_shim.c`.
///
/// # Safety
///
/// `tif` must be null or a valid [`TiffHandle`], and `arg` must be null or point to a valid
/// [`LibtiffRsArgValue`] matching `libtiff_rs_plan_set_field`.
#[no_mangle]
pub unsafe extern "C" fn libtiff_rs_exec_set_field(
    tif: *mut TiffHandle,
    tag: u32,
    arg: *const LibtiffRsArgValue,
) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Caller passes null or a valid live `TiffHandle`.
        let Some(handle) = (unsafe { tif.as_ref() }) else {
            return 0;
        };
        if arg.is_null() || handle.pipe.borrow().is_none() {
            return 0;
        }
        // SAFETY: Checked `arg` non-null above.
        let arg = unsafe { *arg };

        match arg.kind {
            LRS_ARG_PERSAMPLE => {
                set_persample(tif, arg.i64_val != 0);
                1
            }
            LRS_ARG_MATTEING => {
                if arg.u64_val != 0 {
                    apply_set_value(
                        handle,
                        TIFFTAG_EXTRASAMPLES,
                        TagValue::Short(vec![EXTRASAMPLE_ASSOCALPHA]),
                    )
                } else {
                    // SAFETY: `tif` verified valid above.
                    unsafe { TIFFUnsetField(tif, TIFFTAG_EXTRASAMPLES) }
                }
            }
            LRS_ARG_DATATYPE => {
                let mapped = match arg.u64_val as u16 {
                    DATATYPE_VOID => SAMPLEFORMAT_VOID,
                    DATATYPE_INT => SAMPLEFORMAT_INT,
                    DATATYPE_UINT => SAMPLEFORMAT_UINT,
                    DATATYPE_IEEEFP => SAMPLEFORMAT_IEEEFP,
                    _ => {
                        let err = TiffError::InvalidTagValue {
                            tag,
                            message: format!("invalid TIFFTAG_DATATYPE value {}", arg.u64_val),
                        };
                        emit_handle_error(handle, TAG_MODULE, &err);
                        return 0;
                    }
                };
                apply_set_value(handle, TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![mapped]))
            }
            LRS_ARG_U8 | LRS_ARG_U16 | LRS_ARG_U32 | LRS_ARG_U64 => {
                let Some(desc) = lookup_descriptor(handle, tif, tag, TiffDataType::Notype) else {
                    emit_unknown_tag_error(handle, tag);
                    return 0;
                };
                match build_u64_tag_value(&desc, arg.u64_val) {
                    Ok(tv) => apply_set_value(handle, tag, tv),
                    Err(err) => {
                        emit_handle_error(handle, TAG_MODULE, &err);
                        0
                    }
                }
            }
            LRS_ARG_I8 | LRS_ARG_I16 | LRS_ARG_I32 | LRS_ARG_I64 => {
                let Some(desc) = lookup_descriptor(handle, tif, tag, TiffDataType::Notype) else {
                    emit_unknown_tag_error(handle, tag);
                    return 0;
                };
                match build_i64_tag_value(&desc, arg.i64_val) {
                    Ok(tv) => apply_set_value(handle, tag, tv),
                    Err(err) => {
                        emit_handle_error(handle, TAG_MODULE, &err);
                        0
                    }
                }
            }
            LRS_ARG_FLOAT | LRS_ARG_DOUBLE => {
                let Some(desc) = lookup_descriptor(handle, tif, tag, TiffDataType::Notype) else {
                    emit_unknown_tag_error(handle, tag);
                    return 0;
                };
                let tv = f64s_to_tag_value(desc.field_type, &[arg.f64_val], false);
                apply_set_value(handle, tag, tv)
            }
            LRS_ARG_ASCII => {
                if arg.p0.is_null() {
                    let mut pipe_ref = handle.pipe.borrow_mut();
                    pipe_ref.as_mut().expect("checked non-none").unset_field(tag);
                    drop(pipe_ref);
                    handle.dir_arena.borrow_mut().clear();
                    return 1;
                }
                // SAFETY: Caller supplies a valid NUL-terminated C string.
                let mut bytes = unsafe { CStr::from_ptr(arg.p0.cast::<c_char>()) }
                    .to_bytes()
                    .to_vec();
                bytes.push(0);
                apply_set_value(handle, tag, TagValue::Ascii(bytes))
            }
            LRS_ARG_U16_PAIR => apply_set_value(
                handle,
                tag,
                TagValue::Short(vec![arg.pair[0], arg.pair[1]]),
            ),
            LRS_ARG_COLORMAP => set_colormap_impl(handle, &arg),
            LRS_ARG_TRANSFERFUNC => set_transferfunc_impl(handle, &arg),
            LRS_ARG_INKNAMES => set_inknames_impl(handle, arg.count, arg.p0.cast::<c_char>()),
            LRS_ARG_SAMPLE_EXTREME_SCALAR => {
                let (_, spp, _, _) = dir_bps_spp_extra(handle);
                let data = vec![arg.f64_val; usize::from(spp.max(1))];
                apply_set_value(handle, tag, TagValue::Double(data))
            }
            LRS_ARG_SAMPLE_EXTREME_ARRAY => {
                if arg.p0.is_null() || arg.count == 0 {
                    return 0;
                }
                // SAFETY: Caller supplies `arg.count` `f64` elements at `arg.p0`.
                let slice = unsafe { slice::from_raw_parts(arg.p0.cast::<f64>(), arg.count as usize) };
                apply_set_value(handle, tag, TagValue::Double(slice.to_vec()))
            }
            LRS_ARG_C0_ARRAY | LRS_ARG_C16_ARRAY | LRS_ARG_C32_ARRAY => {
                let Some(desc) = lookup_descriptor(handle, tif, tag, TiffDataType::Notype) else {
                    emit_unknown_tag_error(handle, tag);
                    return 0;
                };
                match c_array_to_tag_value(&desc, arg.elem_kind, arg.count as usize, arg.p0) {
                    Ok(tv) => apply_set_value(handle, tag, tv),
                    Err(err) => {
                        emit_handle_error(handle, TAG_MODULE, &err);
                        0
                    }
                }
            }
            _ => 0,
        }
    })
}

fn populate_get_res(
    handle: &TiffHandle,
    tag: u32,
    allow_defaulted: bool,
    plan: LibtiffRsFieldPlan,
    tv: TagValue,
) -> Option<LibtiffRsArgValue> {
    let mut res = LibtiffRsArgValue {
        kind: plan.kind,
        elem_kind: plan.elem_kind,
        ..Default::default()
    };
    match plan.kind {
        LRS_ARG_U8 | LRS_ARG_U16 | LRS_ARG_U32 | LRS_ARG_U64 => {
            res.u64_val = extract_first_u64(&tv)?;
        }
        LRS_ARG_I8 | LRS_ARG_I16 | LRS_ARG_I32 | LRS_ARG_I64 => {
            res.i64_val = extract_first_i64(&tv)?;
        }
        LRS_ARG_FLOAT | LRS_ARG_DOUBLE | LRS_ARG_SAMPLE_EXTREME_SCALAR => {
            let vals = extract_f64_vec(&tv)?;
            let &first = vals.first()?;
            res.f64_val = if tag == TIFFTAG_SMINSAMPLEVALUE {
                vals.into_iter().fold(f64::INFINITY, f64::min)
            } else if tag == TIFFTAG_SMAXSAMPLEVALUE {
                vals.into_iter().fold(f64::NEG_INFINITY, f64::max)
            } else {
                first
            };
        }
        LRS_ARG_ASCII | LRS_ARG_INKNAMES => {
            let TagValue::Ascii(mut bytes) = tv else {
                return None;
            };
            if !bytes.ends_with(&[0]) {
                bytes.push(0);
            }
            let mut arena = handle.dir_arena.borrow_mut();
            res.p0 = arena.alloc_copy_slice(&bytes).cast::<c_void>();
        }
        LRS_ARG_U16_PAIR => match tv {
            TagValue::Short(v) if v.len() >= 2 => res.pair = [v[0], v[1]],
            TagValue::Byte(v) if v.len() >= 2 => {
                res.pair = [u16::from(v[0]), u16::from(v[1])];
            }
            _ => return None,
        },
        LRS_ARG_COLORMAP => {
            let TagValue::Short(v) = tv else {
                return None;
            };
            let n = v.len() / 3;
            if n == 0 || v.len() != n * 3 {
                return None;
            }
            let mut arena = handle.dir_arena.borrow_mut();
            let ptr = arena.alloc_copy_slice(&v);
            // SAFETY: `ptr` holds `3 * n` `u16` elements allocated consecutively in `dir_arena`.
            unsafe {
                res.p0 = ptr.cast::<c_void>();
                res.p1 = ptr.add(n).cast::<c_void>();
                res.p2 = ptr.add(2 * n).cast::<c_void>();
            }
        }
        LRS_ARG_TRANSFERFUNC => {
            let TagValue::Short(v) = tv else {
                return None;
            };
            let (bps, spp, extra, photo) = dir_bps_spp_extra(handle);
            let table_len = 1_usize << bps;
            if v.len() < table_len {
                return None;
            }
            let want_three = spp.saturating_sub(extra) > 1
                && v.len() >= table_len * 3
                && (!allow_defaulted || photo != PHOTOMETRIC_PALETTE);
            if allow_defaulted && !want_three {
                res.elem_kind = 1;
            }
            let copy_len = if want_three { table_len * 3 } else { table_len };
            let mut arena = handle.dir_arena.borrow_mut();
            let ptr = arena.alloc_copy_slice(&v[..copy_len]);
            res.p0 = ptr.cast::<c_void>();
            if want_three {
                // SAFETY: `ptr` holds `3 * table_len` elements in `dir_arena`.
                unsafe {
                    res.p1 = ptr.add(table_len).cast::<c_void>();
                    res.p2 = ptr.add(2 * table_len).cast::<c_void>();
                }
            }
        }
        LRS_ARG_SAMPLE_EXTREME_ARRAY => {
            let mut vals = extract_f64_vec(&tv)?;
            let (_, spp, _, _) = dir_bps_spp_extra(handle);
            let need = usize::from(spp.max(1));
            if vals.len() == 1 && need > 1 {
                vals = vec![vals[0]; need];
            }
            let mut arena = handle.dir_arena.borrow_mut();
            res.p0 = arena.alloc_copy_slice(&vals).cast::<c_void>();
        }
        LRS_ARG_C0_ARRAY | LRS_ARG_C16_ARRAY | LRS_ARG_C32_ARRAY => {
            let mut arena = handle.dir_arena.borrow_mut();
            let (cnt, ptr) = tag_value_into_arena(&mut arena, &tv, plan.elem_kind)?;
            res.count = cnt;
            res.p0 = ptr;
        }
        _ => return None,
    }
    Some(res)
}

/// Plans AND resolves `TIFFGetField` / `TIFFGetFieldDefaulted` in one call, storing all packed
/// scalars and `dir_arena` pointers into `out_res`.
///
/// # Safety
///
/// `tif` must be null or a valid [`TiffHandle`], and `out_res` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn libtiff_rs_exec_get_field(
    tif: *mut TiffHandle,
    tag: u32,
    defaulted: c_int,
    out_res: *mut LibtiffRsArgValue,
) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Caller passes null or a valid live `TiffHandle`.
        let Some(handle) = (unsafe { tif.as_ref() }) else {
            return 0;
        };
        if out_res.is_null() || handle.pipe.borrow().is_none() {
            return 0;
        }
        let allow_defaulted = defaulted != 0;
        let mut res = LibtiffRsArgValue::default();

        match tag {
            TIFFTAG_PERSAMPLE => {
                res.kind = LRS_ARG_PERSAMPLE;
                res.i64_val = i64::from(c_int::from(is_persample(tif)));
                // SAFETY: Checked `out_res` non-null above.
                unsafe { *out_res = res };
                return 1;
            }
            TIFFTAG_MATTEING => {
                let tv = read_tag_value(handle, TIFFTAG_EXTRASAMPLES, allow_defaulted);
                res.u64_val = match tv {
                    Some(TagValue::Short(v)) if v.len() == 1 && v[0] == EXTRASAMPLE_ASSOCALPHA => 1,
                    Some(_) => 0,
                    None => return 0,
                };
                res.kind = LRS_ARG_MATTEING;
                // SAFETY: Checked `out_res` non-null above.
                unsafe { *out_res = res };
                return 1;
            }
            TIFFTAG_DATATYPE => {
                let Some(tv) = read_tag_value(handle, TIFFTAG_SAMPLEFORMAT, allow_defaulted) else {
                    return 0;
                };
                let sf = extract_first_u64(&tv).unwrap_or(u64::from(SAMPLEFORMAT_VOID)) as u16;
                res.u64_val = u64::from(match sf {
                    SAMPLEFORMAT_INT => DATATYPE_INT,
                    SAMPLEFORMAT_UINT => DATATYPE_UINT,
                    SAMPLEFORMAT_IEEEFP => DATATYPE_IEEEFP,
                    _ => DATATYPE_VOID,
                });
                res.kind = LRS_ARG_DATATYPE;
                // SAFETY: Checked `out_res` non-null above.
                unsafe { *out_res = res };
                return 1;
            }
            TIFFTAG_STRIPOFFSETS
            | TIFFTAG_STRIPBYTECOUNTS
            | TIFFTAG_TILEOFFSETS
            | TIFFTAG_TILEBYTECOUNTS => {
                if allow_defaulted {
                    return 0;
                }
                let vals = match load_strile_vec(handle, tag) {
                    Ok(Some(v)) => v,
                    Ok(None) => return 0,
                    Err(err) => {
                        emit_handle_error(handle, "TIFFGetField", &err);
                        return 0;
                    }
                };
                res.kind = LRS_ARG_STRILE_ARRAY;
                if !vals.is_empty() {
                    let mut arena = handle.dir_arena.borrow_mut();
                    res.p0 = arena.alloc_copy_slice(&vals).cast::<c_void>();
                }
                // SAFETY: Checked `out_res` non-null above.
                unsafe { *out_res = res };
                return 1;
            }
            _ => {}
        }

        let Some(tv) = read_tag_value(handle, tag, allow_defaulted) else {
            return 0;
        };

        let plan = if tag == TIFFTAG_DOTRANGE {
            LibtiffRsFieldPlan {
                kind: LRS_ARG_U16_PAIR,
                expected_count: 2,
                elem_kind: LRS_ELEM_U16,
            }
        } else {
            let Some(desc) = lookup_descriptor(handle, tif, tag, TiffDataType::Notype) else {
                return 0;
            };
            let Ok(plan) = classify_descriptor(handle, tag, &desc) else {
                return 0;
            };
            plan
        };

        let Some(resolved) = populate_get_res(handle, tag, allow_defaulted, plan, tv) else {
            return 0;
        };
        // SAFETY: Checked `out_res` non-null above.
        unsafe { *out_res = resolved };
        1
    })
}

/// Formats the active directory via `TiffDocument::print_directory` into a heap buffer freed by
/// [`libtiff_rs_free_printdir_buf`].
///
/// # Safety
///
/// `tif` must be null or a valid [`TiffHandle`], and `out_ptr`/`out_len` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn libtiff_rs_format_printdir(
    tif: *mut TiffHandle,
    flags: c_long,
    out_ptr: *mut *mut c_char,
    out_len: *mut usize,
) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Caller passes null or a valid live `TiffHandle`.
        let Some(handle) = (unsafe { tif.as_ref() }) else {
            return 0;
        };
        if out_ptr.is_null() || out_len.is_null() {
            return 0;
        }
        let formatted = {
            let pipe_ref = handle.pipe.borrow();
            let Some(pipe) = pipe_ref.as_ref() else {
                return 0;
            };
            let mut s = String::new();
            let uflags = u32::try_from(flags).unwrap_or(0);
            if pipe.doc().print_directory(&mut s, uflags).is_err() {
                return 0;
            }
            s.into_bytes()
        };
        let len = formatted.len();
        let raw = if len == 0 {
            ptr::null_mut()
        } else {
            Box::into_raw(formatted.into_boxed_slice()) as *mut c_char
        };
        // SAFETY: Checked `out_ptr` and `out_len` non-null above.
        unsafe {
            *out_ptr = raw;
            *out_len = len;
        }
        1
    })
}

/// Frees a buffer previously allocated by [`libtiff_rs_format_printdir`].
///
/// # Safety
///
/// `ptr` and `len` must match an unfreed allocation returned by [`libtiff_rs_format_printdir`],
/// or `ptr` may be null.
#[no_mangle]
pub unsafe extern "C" fn libtiff_rs_free_printdir_buf(ptr: *mut c_char, len: usize) {
    ffi_guard_void(|| {
        if let Some(nn) = NonNull::new(ptr) {
            if len > 0 {
                let slice_ptr = ptr::slice_from_raw_parts_mut(nn.as_ptr().cast::<u8>(), len);
                // SAFETY: `ptr` and `len` came from `Box::into_raw` on a `Box<[u8]>` in
                // `libtiff_rs_format_printdir`.
                unsafe { drop(Box::from_raw(slice_ptr)) };
            }
        }
    });
}
