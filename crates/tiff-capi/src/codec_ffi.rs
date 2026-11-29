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

//! Codec discovery, registration, and scheme selection C ABI (`tif_compress.c` / `tif_codec.c`).

use std::ffi::{c_char, c_int, CStr, CString};
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock, PoisonError};

use tiff_codecs::registry::CodecRegistry;
use tiff_core::error::{DiagArg, Diagnostic, TiffError};
use tiff_core::tags::{
    COMPRESSION_ADOBE_DEFLATE, COMPRESSION_CCITTFAX3, COMPRESSION_CCITTFAX4, COMPRESSION_CCITTRLE,
    COMPRESSION_CCITTRLEW, COMPRESSION_DEFLATE, COMPRESSION_JBIG, COMPRESSION_JPEG,
    COMPRESSION_LERC, COMPRESSION_LZMA, COMPRESSION_LZW, COMPRESSION_NEXT, COMPRESSION_NONE,
    COMPRESSION_OJPEG, COMPRESSION_PACKBITS, COMPRESSION_PIXARLOG, COMPRESSION_SGILOG,
    COMPRESSION_SGILOG24, COMPRESSION_THUNDERSCAN, COMPRESSION_WEBP, COMPRESSION_ZSTD,
    TIFFTAG_COMPRESSION,
};
use tiff_io::codec_hooks::CodecFactory;

use crate::alloc_ffi::_TIFFmalloc;
use crate::handle::{
    emit_diagnostic_for_handle, ffi_guard_const_ptr, ffi_guard_int, ffi_guard_ptr,
    ffi_guard_result, ffi_guard_void, CTiffCodec, TIFFInitMethod, TiffHandle, TmsizeT,
};

#[cfg(test)]
#[path = "codec_ffi_tests.rs"]
mod codec_ffi_tests;

// Built-in order matches upstream `tif_codec.c` (`_TIFFBuiltinCODECS`).
const BUILTIN_SCHEMES: &[u16] = &[
    COMPRESSION_NONE,
    COMPRESSION_LZW,
    COMPRESSION_PACKBITS,
    COMPRESSION_THUNDERSCAN,
    COMPRESSION_NEXT,
    COMPRESSION_JPEG,
    COMPRESSION_OJPEG,
    COMPRESSION_CCITTRLE,
    COMPRESSION_CCITTRLEW,
    COMPRESSION_CCITTFAX3,
    COMPRESSION_CCITTFAX4,
    COMPRESSION_JBIG,
    COMPRESSION_DEFLATE,
    COMPRESSION_ADOBE_DEFLATE,
    COMPRESSION_PIXARLOG,
    COMPRESSION_SGILOG,
    COMPRESSION_SGILOG24,
    COMPRESSION_LZMA,
    COMPRESSION_ZSTD,
    COMPRESSION_WEBP,
    COMPRESSION_LERC,
];

static NOT_CONFIGURED_SENTINEL: u8 = 0x5A;

#[inline(never)]
unsafe extern "C-unwind" fn c_builtin_codec_init(_tif: *mut TiffHandle, _scheme: c_int) -> c_int {
    1
}

#[inline(never)]
unsafe extern "C-unwind" fn c_not_configured_init(tif: *mut TiffHandle, _scheme: c_int) -> c_int {
    // SAFETY: Volatile read of a private static prevents LLVM ICF from folding this stub with
    // `c_builtin_codec_init`, preserving exact pointer inequality in `TIFFIsCODECConfigured`.
    let _sentinel = unsafe { std::ptr::read_volatile(&raw const NOT_CONFIGURED_SENTINEL) };
    let _ = tif;
    1
}

fn not_configured_init_addr() -> usize {
    c_not_configured_init as unsafe extern "C-unwind" fn(*mut TiffHandle, c_int) -> c_int as usize
}

fn is_init_configured(init: TIFFInitMethod) -> bool {
    match init {
        Some(f) => {
            let addr = f as unsafe extern "C-unwind" fn(*mut TiffHandle, c_int) -> c_int as usize;
            addr != not_configured_init_addr()
        }
        None => false,
    }
}

struct BuiltinCodecTable(Vec<CTiffCodec>);

// SAFETY: Every `CTiffCodec` in `BuiltinCodecTable` holds a leaked `'static` NUL-terminated C
// string pointer and static `extern "C-unwind"` function pointers, never mutated after initialization.
unsafe impl Send for BuiltinCodecTable {}
// SAFETY: Built-in entries are immutable after `OnceLock` initialization.
unsafe impl Sync for BuiltinCodecTable {}

fn leak_c_name(name: &str) -> *const c_char {
    let cstr = CString::new(name).unwrap_or_else(|_| CString::new("unknown").expect("literal valid"));
    Box::leak(cstr.into_boxed_c_str()).as_ptr()
}

fn builtin_init_fn(
    is_configured: bool,
    scheme: u16,
) -> unsafe extern "C-unwind" fn(*mut TiffHandle, c_int) -> c_int {
    let effective_cfg = is_configured && (scheme != COMPRESSION_JBIG || cfg!(feature = "jbig"));
    if effective_cfg {
        c_builtin_codec_init
    } else {
        c_not_configured_init
    }
}

fn builtin_codecs() -> &'static [CTiffCodec] {
    static TABLE: OnceLock<BuiltinCodecTable> = OnceLock::new();
    &TABLE
        .get_or_init(|| {
            let reg = CodecRegistry::default_registry();
            let entries = BUILTIN_SCHEMES
                .iter()
                .filter_map(|&scheme| reg.find_codec(scheme))
                .map(|info| CTiffCodec {
                    name: leak_c_name(info.name.as_ref()),
                    scheme: info.scheme,
                    init: Some(builtin_init_fn(info.is_configured, info.scheme)),
                })
                .collect();
            BuiltinCodecTable(entries)
        })
        .0
}

#[repr(C)]
struct RegisteredCodec {
    codec: CTiffCodec,
    name_ptr: *mut c_char,
}

#[derive(Clone, Copy)]
struct RegisteredPtr(*mut RegisteredCodec);

// SAFETY: Access to `RegisteredPtr` allocations is synchronized by `REGISTERED_CODECS`.
unsafe impl Send for RegisteredPtr {}
// SAFETY: Access to `RegisteredPtr` allocations is synchronized by `REGISTERED_CODECS`.
unsafe impl Sync for RegisteredPtr {}

static REGISTERED_CODECS: Mutex<Vec<RegisteredPtr>> = Mutex::new(Vec::new());

unsafe fn cstr_lossy_or_null(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return "(null)".to_owned();
    }
    // SAFETY: Caller guarantees non-null `ptr` is a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
}

fn registered_codec_init_locked(guard: &[RegisteredPtr], scheme: u16) -> Option<TIFFInitMethod> {
    for &entry in guard.iter().rev() {
        // SAFETY: Every pointer in `REGISTERED_CODECS` stays live while `REGISTERED_CODECS` mutex is held.
        let codec = unsafe { &(*entry.0).codec };
        if codec.scheme == scheme {
            return Some(codec.init);
        }
    }
    None
}

/// Returns the user-registered `TIFFInitMethod` for `scheme` if overridden via `TIFFRegisterCODEC`,
/// copying the function pointer while holding `REGISTERED_CODECS.lock()`.
pub(crate) fn registered_codec_init(scheme: u16) -> Option<TIFFInitMethod> {
    let guard = REGISTERED_CODECS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    registered_codec_init_locked(&guard, scheme)
}

/// Resolves `scheme`'s `TIFFInitMethod` (user-registered override first, then built-in table)
/// while holding `REGISTERED_CODECS.lock()`.
pub(crate) fn find_codec_init(scheme: u16) -> Option<TIFFInitMethod> {
    if let Some(init) = registered_codec_init(scheme) {
        return Some(init);
    }
    for codec in builtin_codecs() {
        if codec.scheme == scheme {
            return Some(codec.init);
        }
    }
    None
}

/// C ABI `TIFFFindCODEC`: returns the registered or built-in codec descriptor for `scheme`, or
/// NULL if unknown.
///
/// # Safety
///
/// Any non-null returned pointer referencing a user-registered codec remains valid only until
/// `TIFFUnRegisterCODEC` removes it.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFFindCODEC(scheme: u16) -> *const CTiffCodec {
    ffi_guard_const_ptr(|| {
        {
            let guard = REGISTERED_CODECS
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for &entry in guard.iter().rev() {
                // SAFETY: Every pointer in `REGISTERED_CODECS` came from `Box::into_raw` and stays
                // valid until removed in `TIFFUnRegisterCODEC`.
                let codec = unsafe { &(*entry.0).codec };
                if codec.scheme == scheme {
                    return codec as *const CTiffCodec;
                }
            }
        }
        for codec in builtin_codecs() {
            if codec.scheme == scheme {
                return codec as *const CTiffCodec;
            }
        }
        null()
    })
}

/// C ABI `TIFFRegisterCODEC`: dynamically registers a compression scheme overriding built-ins.
///
/// # Safety
///
/// `name` must be a valid NUL-terminated C string (or NULL, which returns NULL cleanly).
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFRegisterCODEC(
    scheme: u16,
    name: *const c_char,
    init: TIFFInitMethod,
) -> *mut CTiffCodec {
    ffi_guard_ptr(|| {
        if name.is_null() {
            let diag = Diagnostic::error(
                "TIFFRegisterCODEC",
                "Cannot register compression scheme %u with NULL name",
                vec![DiagArg::U32(u32::from(scheme))],
            );
            // SAFETY: Null `tif` emits via global error handlers only.
            unsafe { emit_diagnostic_for_handle(null_mut(), &diag) };
            return null_mut();
        }
        // SAFETY: Non-null `name` is required to be a valid NUL-terminated C string by C ABI.
        let c_name = unsafe { CStr::from_ptr(name) }.to_owned();
        let name_ptr = c_name.into_raw();
        let node = Box::into_raw(Box::new(RegisteredCodec {
            codec: CTiffCodec {
                name: name_ptr.cast_const(),
                scheme,
                init,
            },
            name_ptr,
        }));
        let mut guard = REGISTERED_CODECS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.push(RegisteredPtr(node));
        // SAFETY: `codec` is the `#[repr(C)]` first field of `RegisteredCodec`.
        unsafe { &raw mut (*node).codec }
    })
}

/// C ABI `TIFFUnRegisterCODEC`: removes and frees a codec previously returned by
/// `TIFFRegisterCODEC`.
///
/// # Safety
///
/// If non-null, `c` must point to a valid [`CTiffCodec`] returned by `TIFFRegisterCODEC` or
/// `TIFFFindCODEC`.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFUnRegisterCODEC(c: *mut CTiffCodec) {
    ffi_guard_void(|| {
        let removed = if c.is_null() {
            None
        } else {
            let mut guard = REGISTERED_CODECS
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard
                .iter()
                .rposition(|entry| {
                    // SAFETY: `entry.0` is live in `REGISTERED_CODECS`.
                    let entry_codec = unsafe { &raw mut (*entry.0).codec };
                    entry_codec == c
                })
                .map(|idx| guard.remove(idx))
        };

        if let Some(entry) = removed {
            // SAFETY: Lock has been released and `entry.0` was removed uniquely from
            // `REGISTERED_CODECS`, so we have exclusive ownership to free both `RegisteredCodec`
            // and its owned `CString`.
            let boxed = unsafe { Box::from_raw(entry.0) };
            // SAFETY: `boxed.name_ptr` came from `CString::into_raw()` in `TIFFRegisterCODEC`.
            drop(unsafe { CString::from_raw(boxed.name_ptr) });
            return;
        }

        let name_str = if c.is_null() {
            "(null)".to_owned()
        } else {
            // SAFETY: Non-null unregistered `c` is required to be a readable `CTiffCodec` per C ABI.
            unsafe { cstr_lossy_or_null((*c).name) }
        };
        let diag = Diagnostic::error(
            "TIFFUnRegisterCODEC",
            "Cannot remove compression scheme %s; not registered",
            vec![DiagArg::Str(name_str)],
        );
        // SAFETY: Null `tif` emits via global error handlers only.
        unsafe { emit_diagnostic_for_handle(null_mut(), &diag) };
    });
}

/// C ABI `TIFFIsCODECConfigured`: returns `1` if `scheme` resolves to a configured codec, else `0`.
///
/// # Safety
///
/// Thread-safe C ABI lookup; safe to call at any time.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFIsCODECConfigured(scheme: u16) -> c_int {
    ffi_guard_int(|| c_int::from(find_codec_init(scheme).is_some_and(is_init_configured)))
}

/// C ABI `TIFFGetConfiguredCODECs`: returns a `_TIFFmalloc`-allocated NULL-terminated array of
/// configured built-in and user-registered codecs; caller frees via `_TIFFfree`.
///
/// # Safety
///
/// Returned non-null pointer must be freed by the caller with `_TIFFfree`.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFGetConfiguredCODECs() -> *mut CTiffCodec {
    ffi_guard_ptr(|| {
        let mut entries: Vec<CTiffCodec> = Vec::new();
        {
            let guard = REGISTERED_CODECS
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for &entry in guard.iter().rev() {
                // SAFETY: Every pointer in `REGISTERED_CODECS` is valid while holding the lock.
                let codec = unsafe { (*entry.0).codec };
                if is_init_configured(codec.init) {
                    entries.push(codec);
                }
            }
            for c in builtin_codecs() {
                let effective_init =
                    registered_codec_init_locked(&guard, c.scheme).unwrap_or(c.init);
                if is_init_configured(effective_init) {
                    entries.push(*c);
                }
            }
        }

        let Some(bytes_tmsize) = entries
            .len()
            .checked_add(1)
            .and_then(|slots| slots.checked_mul(size_of::<CTiffCodec>()))
            .and_then(|bytes| TmsizeT::try_from(bytes).ok())
        else {
            return null_mut();
        };
        // SAFETY: Allocates via libc `_TIFFmalloc` so callers can pass the result to `_TIFFfree`.
        let raw = unsafe { _TIFFmalloc(bytes_tmsize) }.cast::<CTiffCodec>();
        if raw.is_null() {
            return null_mut();
        }
        for (idx, codec) in entries.iter().enumerate() {
            // SAFETY: `raw` holds `entries.len() + 1` contiguous `CTiffCodec` slots.
            unsafe { raw.add(idx).write(*codec) };
        }
        // SAFETY: Final slot writes the zero/NULL sentinel expected by C callers.
        unsafe {
            raw.add(entries.len()).write(CTiffCodec {
                name: null(),
                scheme: 0,
                init: None,
            });
        }
        raw
    })
}

/// C ABI `TIFFSetCompressionScheme`: invokes the registered or built-in codec `init` callback
/// for `scheme` without mutating `TIFFTAG_COMPRESSION`, returning `1` on success/unknown and `0`
/// on invalid scheme or codec failure.
///
/// # Safety
///
/// `tif` must be a valid [`TiffHandle`] pointer obtained from `TIFFOpen*`/`TIFFClientOpen*`.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFSetCompressionScheme(
    tif: *mut TiffHandle,
    scheme: c_int,
) -> c_int {
    // SAFETY: Caller guarantees null or live `TiffHandle`.
    let codec_init_opt = unsafe {
        ffi_guard_result(tif, "TIFFSetCompressionScheme", None, |handle| {
            let Ok(scheme_u16) = u16::try_from(scheme) else {
                return Err(TiffError::InvalidTagValue {
                    tag: TIFFTAG_COMPRESSION,
                    message: format!("Invalid compression scheme {scheme}"),
                });
            };
            if handle.pipe.borrow().is_none() {
                return Ok(None);
            }
            Ok(Some(find_codec_init(scheme_u16)))
        })
    };

    let Some(codec_init) = codec_init_opt else {
        return 0;
    };
    match codec_init {
        Some(Some(init_fn)) => ffi_guard_int(|| {
            // SAFETY: No `pipe` borrow is held so `init_fn` may re-entrantly query/mutate `tif`.
            unsafe { init_fn(tif, scheme) }
        }),
        Some(None) => 0,
        None => 1,
    }
}
