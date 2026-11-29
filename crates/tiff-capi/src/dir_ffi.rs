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

//! Directory navigation, creation, writing, and strile lookup C ABI (`tif_dir.c` / `tif_dirread.c`
//! / `tif_dirwrite.c`).

use std::borrow::Cow;
use std::ffi::{c_char, c_int, CStr};

use tiff_codecs::pipeline::TiffPipeline;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::{TiffDataType, TIFFTAG_IMAGEWIDTH};
use tiff_io::directory::{TiffDocument, TIFF_NON_EXISTENT_DIR_NUMBER};
use tiff_io::field::{FieldCount, FieldDescriptor, FieldRegistry, SetGetFieldType};
use tiff_io::stream::OpenAccess;

use crate::handle::{
    ffi_guard_int, ffi_guard_result, ffi_guard_val, ffi_guard_void, CTiffField, CTiffFieldArray,
    TiffHandle, ToffT,
};

#[cfg(test)]
#[path = "dir_ffi_tests.rs"]
mod dir_ffi_tests;

type TdirT = u32;

const MAX_FIELD_SUBARRAY_DEPTH: usize = 8;

const SETGET_VARIANTS: [SetGetFieldType; 52] = [
    SetGetFieldType::Undefined,
    SetGetFieldType::Ascii,
    SetGetFieldType::Uint8,
    SetGetFieldType::Sint8,
    SetGetFieldType::Uint16,
    SetGetFieldType::Sint16,
    SetGetFieldType::Uint32,
    SetGetFieldType::Sint32,
    SetGetFieldType::Uint64,
    SetGetFieldType::Sint64,
    SetGetFieldType::Float,
    SetGetFieldType::Double,
    SetGetFieldType::Ifd8,
    SetGetFieldType::Int,
    SetGetFieldType::Uint16Pair,
    SetGetFieldType::C0Ascii,
    SetGetFieldType::C0Uint8,
    SetGetFieldType::C0Sint8,
    SetGetFieldType::C0Uint16,
    SetGetFieldType::C0Sint16,
    SetGetFieldType::C0Uint32,
    SetGetFieldType::C0Sint32,
    SetGetFieldType::C0Uint64,
    SetGetFieldType::C0Sint64,
    SetGetFieldType::C0Float,
    SetGetFieldType::C0Double,
    SetGetFieldType::C0Ifd8,
    SetGetFieldType::C16Ascii,
    SetGetFieldType::C16Uint8,
    SetGetFieldType::C16Sint8,
    SetGetFieldType::C16Uint16,
    SetGetFieldType::C16Sint16,
    SetGetFieldType::C16Uint32,
    SetGetFieldType::C16Sint32,
    SetGetFieldType::C16Uint64,
    SetGetFieldType::C16Sint64,
    SetGetFieldType::C16Float,
    SetGetFieldType::C16Double,
    SetGetFieldType::C16Ifd8,
    SetGetFieldType::C32Ascii,
    SetGetFieldType::C32Uint8,
    SetGetFieldType::C32Sint8,
    SetGetFieldType::C32Uint16,
    SetGetFieldType::C32Sint16,
    SetGetFieldType::C32Uint32,
    SetGetFieldType::C32Sint32,
    SetGetFieldType::C32Uint64,
    SetGetFieldType::C32Sint64,
    SetGetFieldType::C32Float,
    SetGetFieldType::C32Double,
    SetGetFieldType::C32Ifd8,
    SetGetFieldType::Other,
];

fn set_get_from_c_int(raw: c_int) -> SetGetFieldType {
    usize::try_from(raw)
        .ok()
        .and_then(|idx| SETGET_VARIANTS.get(idx).copied())
        .unwrap_or(SetGetFieldType::Other)
}

unsafe fn convert_c_field(
    cf: &CTiffField,
    module: &'static str,
    depth: usize,
) -> TiffResult<FieldDescriptor> {
    let raw_type = u16::try_from(cf.field_type)
        .map_err(|_| TiffError::invalid_argument(module, "Invalid TIFFDataType in %s"))?;
    let Some(field_type) = TiffDataType::from_u16(raw_type) else {
        return Err(TiffError::invalid_argument(
            module,
            "Unknown TIFFDataType in %s",
        ));
    };
    let name = if cf.field_name.is_null() {
        Cow::Owned(format!("Tag {}", cf.field_tag))
    } else {
        // SAFETY: Caller guarantees non-null `field_name` is a valid NUL-terminated C string.
        let s = unsafe { CStr::from_ptr(cf.field_name) }
            .to_string_lossy()
            .into_owned();
        Cow::Owned(s)
    };
    let sub_fields = if !cf.field_subfields.is_null() && depth < MAX_FIELD_SUBARRAY_DEPTH {
        // SAFETY: Caller guarantees non-null `field_subfields` points to a readable `CTiffFieldArray`.
        Some(unsafe { convert_c_field_vec(cf.field_subfields, module, depth + 1) }?)
    } else {
        None
    };

    Ok(FieldDescriptor {
        tag: cf.field_tag,
        read_count: FieldCount::from_raw(cf.field_readcount),
        write_count: FieldCount::from_raw(cf.field_writecount),
        field_type,
        field_bit: cf.field_bit,
        ok_to_change: cf.field_oktochange != 0,
        pass_count: cf.field_passcount != 0,
        name,
        is_anonymous: cf.field_anonymous != 0,
        set_get_type: set_get_from_c_int(cf.set_get_field_type),
        sub_fields,
    })
}

unsafe fn convert_c_field_vec(
    arr_ptr: *const CTiffFieldArray,
    module: &'static str,
    depth: usize,
) -> TiffResult<Vec<FieldDescriptor>> {
    if arr_ptr.is_null() {
        return Err(TiffError::invalid_argument(
            module,
            "NULL TIFFFieldArray pointer in %s",
        ));
    }
    // SAFETY: Caller guarantees non-null `arr_ptr` points to a valid `CTiffFieldArray`.
    let arr = unsafe { &*arr_ptr };
    if arr.count == 0 {
        return Ok(Vec::new());
    }
    if arr.fields.is_null() {
        return Err(TiffError::invalid_argument(
            module,
            "NULL fields buffer in non-empty TIFFFieldArray in %s",
        ));
    }
    let count = arr.count as usize;
    if count
        .checked_mul(std::mem::size_of::<CTiffField>())
        .is_none_or(|bytes| bytes > isize::MAX as usize)
    {
        return Err(TiffError::invalid_argument(
            module,
            "Field array byte size overflows address space in %s",
        ));
    }
    // SAFETY: Caller guarantees `arr.fields` points to `count` initialized `CTiffField` items
    // within `isize::MAX` total bytes.
    let slice = unsafe { std::slice::from_raw_parts(arr.fields, count) };
    let mut descs = Vec::with_capacity(count);
    for cf in slice {
        // SAFETY: Every element in `slice` is guaranteed initialized per C ABI.
        descs.push(unsafe { convert_c_field(cf, module, depth) }?);
    }
    Ok(descs)
}

unsafe fn registry_from_c_array(
    arr_ptr: *const CTiffFieldArray,
    module: &'static str,
) -> TiffResult<FieldRegistry> {
    // SAFETY: Caller guarantees `arr_ptr` and its entries follow `CTiffFieldArray` contract.
    let descs = unsafe { convert_c_field_vec(arr_ptr, module, 0) }?;
    Ok(FieldRegistry::from_descriptors(descs))
}

unsafe fn handle_ref<'a>(tif: *mut TiffHandle) -> Option<&'a TiffHandle> {
    if tif.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees non-null `tif` points to a live `TiffHandle`.
    Some(unsafe { &*tif })
}

unsafe fn pipe_bool_op(
    tif: *mut TiffHandle,
    module: &str,
    reset_on_true: bool,
    preserve_cur_dir: bool,
    readonly_early_true: bool,
    f: &mut dyn FnMut(&mut TiffPipeline) -> TiffResult<bool>,
) -> c_int {
    // SAFETY: Null/validity contract upheld by caller; `ffi_guard_result` checks `tif.is_null()`.
    unsafe {
        ffi_guard_result(tif, module, 0, |handle| {
            let mut pipe_ref = handle.borrow_pipe_mut(module)?;
            let Some(pipe) = pipe_ref.as_mut() else {
                return Ok(0);
            };
            if readonly_early_true && pipe.doc().mode().access == OpenAccess::Read {
                return Ok(1);
            }
            let ok = f(pipe)?;
            if ok {
                handle.sync_doc_flags_from_doc(pipe.doc(), preserve_cur_dir);
                if reset_on_true {
                    drop(pipe_ref);
                    handle.been_writing.set(false);
                    handle.reset_dir_caches();
                }
            }
            Ok(c_int::from(ok))
        })
    }
}

unsafe fn pipe_doc_bool_op(
    tif: *mut TiffHandle,
    module: &'static str,
    reset_on_true: bool,
    preserve_cur_dir: bool,
    f: &mut dyn FnMut(&mut TiffDocument) -> TiffResult<()>,
) -> c_int {
    // SAFETY: Validated inside `pipe_bool_op`.
    unsafe {
        pipe_bool_op(
            tif,
            module,
            reset_on_true,
            preserve_cur_dir,
            false,
            &mut |pipe| pipe.doc_mut().and_then(&mut *f).map(|()| true),
        )
    }
}

unsafe fn pipe_create_op(
    tif: *mut TiffHandle,
    module: &'static str,
    f: &mut dyn FnMut(&mut TiffDocument) -> TiffResult<()>,
) -> c_int {
    // SAFETY: Null/validity contract upheld by caller; `ffi_guard_result` checks `tif.is_null()`.
    unsafe {
        ffi_guard_result(tif, module, -1, |handle| {
            let mut pipe_ref = handle.borrow_pipe_mut(module)?;
            let Some(pipe) = pipe_ref.as_mut() else {
                return Ok(-1);
            };
            pipe.doc_mut().and_then(&mut *f)?;
            handle.sync_doc_flags_from_doc(pipe.doc(), false);
            drop(pipe_ref);
            handle.been_writing.set(false);
            handle.reset_dir_caches();
            Ok(0)
        })
    }
}

unsafe fn lookup_strile_with_err(
    tif: *mut TiffHandle,
    strile: u32,
    pb_err: *mut c_int,
    module: &'static str,
    is_offset: bool,
) -> u64 {
    if !pb_err.is_null() {
        // SAFETY: Non-null `pb_err` is writable per C ABI; default to error state (`1`) first.
        unsafe { *pb_err = 1 };
    }
    // SAFETY: Null/validity contract upheld by caller; `ffi_guard_result` checks `tif.is_null()`.
    unsafe {
        ffi_guard_result(tif, module, 0, |handle| {
            let mut pipe_ref = handle.borrow_pipe_mut(module)?;
            let Some(pipe) = pipe_ref.as_mut() else {
                return Ok(0);
            };
            let res = pipe.doc_mut().and_then(|doc| {
                if is_offset {
                    doc.get_strile_offset_with_err(strile)
                } else {
                    doc.get_strile_byte_count_with_err(strile)
                }
            });
            match res {
                Ok(v) => {
                    if !pb_err.is_null() {
                        // SAFETY: Non-null `pb_err` is writable per C ABI; clear error flag only on Ok.
                        *pb_err = 0;
                    }
                    Ok(v)
                }
                // Match upstream `_TIFFGetStrileOffsetOrByteCountValue`: OOB strile / unset strile array
                // sets `*pb_err = 1` and returns `0` without noisy error diagnostics.
                Err(TiffError::InvalidArgument { .. }) => Ok(0),
                Err(err) => Err(err),
            }
        })
    }
}

/// C ABI `TIFFReadDirectory`: advances to the next directory in the main IFD chain or SubIFD
/// sibling chain, returning `1` on success and `0` at end-of-chain or on error.
///
/// # Safety
///
/// `tif` must be a valid [`TiffHandle`] pointer (or null, which returns `0`).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFReadDirectory(tif: *mut TiffHandle) -> c_int {
    // SAFETY: Validated inside `pipe_bool_op`.
    unsafe { pipe_bool_op(tif, "TIFFReadDirectory", true, false, false, &mut TiffPipeline::read_directory) }
}

/// C ABI `TIFFReadCustomDirectory`: loads a private IFD at `diroff` using custom field schema
/// `infoarray`, returning `1` on success and `0` on failure.
///
/// # Safety
///
/// `tif` and `infoarray` must point to valid structures.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFReadCustomDirectory(
    tif: *mut TiffHandle,
    diroff: ToffT,
    infoarray: *const CTiffFieldArray,
) -> c_int {
    // SAFETY: `pipe_doc_bool_op` checks null `tif`, and `registry_from_c_array` checks `infoarray`.
    unsafe {
        pipe_doc_bool_op(tif, "TIFFReadCustomDirectory", true, true, &mut |doc| {
            let reg = registry_from_c_array(infoarray, "TIFFReadCustomDirectory")?;
            doc.read_custom_directory(diroff, &reg)
        })
    }
}

/// C ABI `TIFFReadEXIFDirectory`: loads an EXIF private IFD at `diroff`, returning `1` on success.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFReadEXIFDirectory(tif: *mut TiffHandle, diroff: ToffT) -> c_int {
    // SAFETY: Validated inside `pipe_doc_bool_op`.
    unsafe {
        pipe_doc_bool_op(tif, "TIFFReadEXIFDirectory", true, true, &mut |doc| {
            doc.read_exif_directory(diroff)
        })
    }
}

/// C ABI `TIFFReadGPSDirectory`: loads a GPS private IFD at `diroff`, returning `1` on success.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFReadGPSDirectory(tif: *mut TiffHandle, diroff: ToffT) -> c_int {
    // SAFETY: Validated inside `pipe_doc_bool_op`.
    unsafe {
        pipe_doc_bool_op(tif, "TIFFReadGPSDirectory", true, true, &mut |doc| {
            doc.read_gps_directory(diroff)
        })
    }
}

/// C ABI `TIFFCreateDirectory`: initializes a new blank image directory, returning `0` on success
/// and `-1` on failure.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFCreateDirectory(tif: *mut TiffHandle) -> c_int {
    // SAFETY: Validated inside `pipe_create_op`.
    unsafe {
        pipe_create_op(
            tif,
            "TIFFCreateDirectory",
            &mut TiffDocument::create_directory,
        )
    }
}

/// C ABI `TIFFCreateCustomDirectory`: initializes a blank custom directory using `infoarray`,
/// returning `0` on success and `-1` on failure.
///
/// # Safety
///
/// `tif` and `infoarray` must point to valid structures.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFCreateCustomDirectory(
    tif: *mut TiffHandle,
    infoarray: *const CTiffFieldArray,
) -> c_int {
    // SAFETY: `pipe_create_op` checks null `tif`, and `registry_from_c_array` checks `infoarray`.
    unsafe {
        pipe_create_op(tif, "TIFFCreateCustomDirectory", &mut |doc| {
            let reg = registry_from_c_array(infoarray, "TIFFCreateCustomDirectory")?;
            doc.create_custom_directory(&reg)
        })
    }
}

/// C ABI `TIFFCreateEXIFDirectory`: initializes a blank EXIF directory, returning `0` on success
/// and `-1` on failure.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFCreateEXIFDirectory(tif: *mut TiffHandle) -> c_int {
    // SAFETY: Validated inside `pipe_create_op`.
    unsafe {
        pipe_create_op(
            tif,
            "TIFFCreateEXIFDirectory",
            &mut TiffDocument::create_exif_directory,
        )
    }
}

/// C ABI `TIFFCreateGPSDirectory`: initializes a blank GPS directory, returning `0` on success and
/// `-1` on failure.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFCreateGPSDirectory(tif: *mut TiffHandle) -> c_int {
    // SAFETY: Validated inside `pipe_create_op`.
    unsafe {
        pipe_create_op(
            tif,
            "TIFFCreateGPSDirectory",
            &mut TiffDocument::create_gps_directory,
        )
    }
}

/// C ABI `TIFFFreeDirectory`: releases cached directory fields, codec state, and tracked strile
/// allocations.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFFreeDirectory(tif: *mut TiffHandle) {
    ffi_guard_void(|| {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return;
        };
        if let Ok(mut pipe_ref) = handle.pipe.try_borrow_mut() {
            if let Some(pipe) = pipe_ref.as_mut() {
                pipe.free_directory();
                handle.sync_doc_flags_from_doc(pipe.doc(), false);
            }
        }
        handle.been_writing.set(false);
        handle.reset_dir_caches();
    });
}

/// C ABI `TIFFLastDirectory`: returns `1` if no subsequent sibling directory follows, else `0`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFLastDirectory(tif: *mut TiffHandle) -> c_int {
    ffi_guard_int(|| {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return 0;
        };
        let Ok(pipe_ref) = handle.pipe.try_borrow() else {
            return 0;
        };
        let Some(pipe) = pipe_ref.as_ref() else {
            return 0;
        };
        c_int::from(pipe.doc().last_directory())
    })
}

/// C ABI `TIFFSetDirectory`: seeks to zero-based main IFD `dirn`, returning `1` on success and `0`
/// otherwise.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSetDirectory(tif: *mut TiffHandle, dirn: TdirT) -> c_int {
    // SAFETY: Validated inside `pipe_bool_op`.
    unsafe {
        pipe_bool_op(tif, "TIFFSetDirectory", true, false, false, &mut |pipe| {
            pipe.set_directory(dirn)
        })
    }
}

/// C ABI `TIFFSetSubDirectory`: loads the IFD at byte offset `diroff`, returning `1` on success
/// and `0` on error.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSetSubDirectory(tif: *mut TiffHandle, diroff: u64) -> c_int {
    if diroff == 0 {
        ffi_guard_int(|| {
            // SAFETY: Null check precedes dereference.
            let Some(handle) = (unsafe { handle_ref(tif) }) else {
                return 0;
            };
            if let Ok(mut pipe_ref) = handle.pipe.try_borrow_mut() {
                if let Some(pipe) = pipe_ref.as_mut() {
                    pipe.free_directory();
                    handle.sync_doc_flags_from_doc(pipe.doc(), false);
                }
            }
            handle.current_directory.set(TIFF_NON_EXISTENT_DIR_NUMBER);
            handle.current_dir_offset.set(0);
            handle.is_tiled.set(false);
            handle.been_writing.set(false);
            handle.reset_dir_caches();
            0
        });
        return 0;
    }
    // SAFETY: Validated inside `pipe_bool_op`.
    unsafe {
        pipe_bool_op(
            tif,
            "TIFFSetSubDirectory",
            true,
            false,
            false,
            &mut |pipe| pipe.set_sub_directory(diroff).map(|()| true),
        )
    }
}

/// C ABI `TIFFUnlinkDirectory`: unlinks 1-based directory `dirn` from the main IFD chain, returning
/// `1` on success and `0` on failure.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFUnlinkDirectory(tif: *mut TiffHandle, dirn: TdirT) -> c_int {
    // SAFETY: Validated inside `pipe_doc_bool_op`.
    unsafe {
        pipe_doc_bool_op(tif, "TIFFUnlinkDirectory", true, false, &mut |doc| {
            doc.unlink_directory(dirn)
        })
    }
}

/// C ABI `TIFFWriteDirectory`: flushes pixel data, writes the active directory, and clears the
/// active working directory, returning `1` on success and `0` on error.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFWriteDirectory(tif: *mut TiffHandle) -> c_int {
    // SAFETY: Validated inside `pipe_bool_op`.
    unsafe {
        pipe_bool_op(tif, "TIFFWriteDirectory", true, false, true, &mut |pipe| {
            pipe.write_directory().map(|()| true)
        })
    }
}

/// C ABI `TIFFWriteCustomDirectory`: writes the active custom directory to disk and stores its
/// offset in `*pdiroff`, returning `1` on success and `0` on failure.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`], and `pdiroff` must be a valid writable `uint64_t*`.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFWriteCustomDirectory(
    tif: *mut TiffHandle,
    pdiroff: *mut u64,
) -> c_int {
    // SAFETY: Null `tif` checked inside `pipe_doc_bool_op` and null `pdiroff` checked before write.
    unsafe {
        pipe_doc_bool_op(tif, "TIFFWriteCustomDirectory", true, false, &mut |doc| {
            if pdiroff.is_null() {
                return Err(TiffError::invalid_argument(
                    "TIFFWriteCustomDirectory",
                    "NULL offset output pointer in %s",
                ));
            }
            let off = doc.write_custom_directory()?;
            *pdiroff = off;
            Ok(())
        })
    }
}

/// C ABI `TIFFCheckpointDirectory`: writes/updates the active directory without clearing it,
/// returning `1` on success and `0` on failure.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFCheckpointDirectory(tif: *mut TiffHandle) -> c_int {
    // SAFETY: Validated inside `pipe_bool_op`.
    unsafe {
        pipe_bool_op(
            tif,
            "TIFFCheckpointDirectory",
            false,
            false,
            true,
            &mut |pipe| pipe.checkpoint_directory().map(|()| true),
        )
    }
}

/// C ABI `TIFFRewriteDirectory`: rewrites the active main IFD in place or relocates it at EOF,
/// returning `1` on success and `0` on failure.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFRewriteDirectory(tif: *mut TiffHandle) -> c_int {
    // SAFETY: Validated inside `pipe_bool_op`.
    unsafe {
        pipe_bool_op(
            tif,
            "TIFFRewriteDirectory",
            true,
            false,
            false,
            &mut |pipe| pipe.rewrite_directory().map(|()| true),
        )
    }
}

/// C ABI `TIFFCurrentDirectory`: returns the zero-based current IFD index, or
/// `TIFF_NON_EXISTENT_DIR_NUMBER` (`u32::MAX`) if unset/custom/null.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFCurrentDirectory(tif: *mut TiffHandle) -> TdirT {
    ffi_guard_val(TIFF_NON_EXISTENT_DIR_NUMBER, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return TIFF_NON_EXISTENT_DIR_NUMBER;
        };
        if handle.pipe.try_borrow().is_ok_and(|pipe_ref| pipe_ref.is_none()) {
            return TIFF_NON_EXISTENT_DIR_NUMBER;
        }
        handle.current_directory.get()
    })
}

/// C ABI `TIFFNumberOfDirectories`: counts directories along the main IFD chain.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFNumberOfDirectories(tif: *mut TiffHandle) -> TdirT {
    // SAFETY: Null/validity contract upheld by caller; `ffi_guard_result` checks `tif.is_null()`.
    unsafe {
        ffi_guard_result(tif, "TIFFNumberOfDirectories", 0, |handle| {
            let mut pipe_ref = handle.borrow_pipe_mut("TIFFNumberOfDirectories")?;
            let Some(pipe) = pipe_ref.as_mut() else {
                return Ok(0);
            };
            pipe.doc_mut().and_then(TiffDocument::number_of_directories)
        })
    }
}

/// C ABI `TIFFCurrentDirOffset`: returns the byte offset of the active directory, or `0`.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFCurrentDirOffset(tif: *mut TiffHandle) -> u64 {
    ffi_guard_val(0, || {
        // SAFETY: Null check precedes dereference.
        let Some(handle) = (unsafe { handle_ref(tif) }) else {
            return 0;
        };
        if handle.pipe.try_borrow().is_ok_and(|pipe_ref| pipe_ref.is_none()) {
            return 0;
        }
        handle.current_dir_offset.get()
    })
}

/// C ABI `TIFFDeferStrileArrayWriting`: enables deferred placeholder strile array writing on the
/// current directory, returning `1` on success and `0` on failure.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFDeferStrileArrayWriting(tif: *mut TiffHandle) -> c_int {
    // SAFETY: Validated inside `pipe_bool_op`.
    unsafe {
        pipe_bool_op(
            tif,
            "TIFFDeferStrileArrayWriting",
            false,
            false,
            false,
            &mut |pipe| pipe.defer_strile_array_writing().map(|()| true),
        )
    }
}

/// C ABI `TIFFForceStrileArrayWriting`: forces deferred strile arrays onto disk, returning `1` on
/// success and `0` on failure.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFForceStrileArrayWriting(tif: *mut TiffHandle) -> c_int {
    // SAFETY: Validated inside `pipe_bool_op`.
    unsafe {
        pipe_bool_op(
            tif,
            "TIFFForceStrileArrayWriting",
            false,
            false,
            false,
            &mut |pipe| pipe.force_strile_array_writing().map(|()| true),
        )
    }
}

/// C ABI `TIFFGetStrileOffset`: returns the byte offset for `strile`, or `0` on error.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFGetStrileOffset(tif: *mut TiffHandle, strile: u32) -> u64 {
    // SAFETY: Null `pbErr` is explicitly accepted by `TIFFGetStrileOffsetWithErr`.
    unsafe { TIFFGetStrileOffsetWithErr(tif, strile, std::ptr::null_mut()) }
}

/// C ABI `TIFFGetStrileOffsetWithErr`: returns the byte offset for `strile`, setting `*pb_err`
/// (`0` on success, `1` on error) when non-null.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null), and non-null `pb_err` must be writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFGetStrileOffsetWithErr(
    tif: *mut TiffHandle,
    strile: u32,
    pb_err: *mut c_int,
) -> u64 {
    // SAFETY: Checks null pointers inside `lookup_strile_with_err`.
    unsafe { lookup_strile_with_err(tif, strile, pb_err, "TIFFGetStrileOffsetWithErr", true) }
}

/// C ABI `TIFFGetStrileByteCount`: returns the compressed byte count for `strile`, or `0` on error.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFGetStrileByteCount(tif: *mut TiffHandle, strile: u32) -> u64 {
    // SAFETY: Null `pbErr` is explicitly accepted by `TIFFGetStrileByteCountWithErr`.
    unsafe { TIFFGetStrileByteCountWithErr(tif, strile, std::ptr::null_mut()) }
}

/// C ABI `TIFFGetStrileByteCountWithErr`: returns the compressed byte count for `strile`, setting
/// `*pb_err` (`0` on success, `1` on error) when non-null.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null), and non-null `pb_err` must be writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFGetStrileByteCountWithErr(
    tif: *mut TiffHandle,
    strile: u32,
    pb_err: *mut c_int,
) -> u64 {
    // SAFETY: Checks null pointers inside `lookup_strile_with_err`.
    unsafe {
        lookup_strile_with_err(
            tif,
            strile,
            pb_err,
            "TIFFGetStrileByteCountWithErr",
            false,
        )
    }
}

/// C ABI `TIFFSetupStrips`: allocates zero-initialized strip/tile offset and byte-count arrays when
/// unset, returning `1` on success and `0` on failure.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSetupStrips(tif: *mut TiffHandle) -> c_int {
    // SAFETY: Validated inside `pipe_doc_bool_op`.
    unsafe { pipe_doc_bool_op(tif, "TIFFSetupStrips", false, false, &mut TiffDocument::setup_strips) }
}

/// C ABI `TIFFWriteCheck`: verifies writability, strip/tile consistency (`tiles`), `ImageWidth`
/// presence, strile array allocation, and non-zero scanline/tile size before writing data.
///
/// # Safety
///
/// `tif` must point to a valid [`TiffHandle`] (or null) and non-null `module` must be a valid
/// NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFWriteCheck(
    tif: *mut TiffHandle,
    tiles: c_int,
    module: *const c_char,
) -> c_int {
    let mod_name = if module.is_null() {
        Cow::Borrowed("TIFFWriteCheck")
    } else {
        // SAFETY: Caller guarantees non-null `module` is a valid NUL-terminated C string.
        unsafe { CStr::from_ptr(module) }.to_string_lossy()
    };
    // SAFETY: Validated inside `pipe_bool_op`.
    unsafe {
        pipe_bool_op(tif, &mod_name, false, false, false, &mut |pipe| {
            if !pipe.doc().mode().access.allows_write() {
                return Err(TiffError::Io {
                    kind: std::io::ErrorKind::PermissionDenied,
                    message: "File not open for writing".into(),
                });
            }
            let expect_tiled = tiles != 0;
            if expect_tiled != pipe.doc().is_tiled() {
                return Err(TiffError::InvalidIfd(
                    if expect_tiled {
                        "Can not write tiles to a striped image"
                    } else {
                        "Can not write scanlines to a tiled image"
                    }
                    .into(),
                ));
            }
            if pipe.doc().get_field(TIFFTAG_IMAGEWIDTH).is_none() {
                return Err(TiffError::InvalidIfd(
                    "Must set \"ImageWidth\" before writing data".into(),
                ));
            }
            pipe.doc_mut().and_then(TiffDocument::setup_strips)?;
            if expect_tiled {
                let _ = pipe.tile_size64()?;
            }
            let _ = pipe.scanline_size64()?;
            Ok(true)
        })
    }
}
