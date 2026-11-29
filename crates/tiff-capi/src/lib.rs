//! Drop-in C ABI implementation for `libtiff.so.6` / `libtiff.a`.

use std::ffi::c_char;

const VERSION_STR: &[u8] = b"LIBTIFF, Version 4.7.2 (libtiff-rs)\nCopyright (c) 1988-1996 Sam Leffler\nCopyright (c) 1991-1996 Silicon Graphics, Inc.\0";

/// Placeholder `TIFFGetVersion` for Stage 0 scaffolding; full C ABI implemented in Stage 6.
#[no_mangle]
pub extern "C" fn TIFFGetVersion() -> *const c_char {
    VERSION_STR.as_ptr() as *const c_char
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    extern "C" {
        fn libtiff_rs_variadic_shim_abi_marker() -> i32;
        fn libtiff_rs_jpeg_bridge_abi_marker() -> i32;
    }

    #[test]
    fn test_tiff_get_version() {
        let ver = unsafe { CStr::from_ptr(TIFFGetVersion()) }
            .to_str()
            .expect("valid UTF-8");
        assert!(ver.starts_with("LIBTIFF, Version 4.7.2"));
        assert!(ver.contains("libtiff-rs"));
    }

    #[test]
    fn test_c_shim_markers() {
        unsafe {
            assert_eq!(libtiff_rs_variadic_shim_abi_marker(), 1);
            assert_eq!(libtiff_rs_jpeg_bridge_abi_marker(), 1);
        }
    }
}
