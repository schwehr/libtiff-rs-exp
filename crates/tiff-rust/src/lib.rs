//! Idiomatic safe Rust interface to `libtiff-rs`.

/// Smoke check confirming linkage with `tiff-rgba`.
pub fn rust_api_version() -> &'static str {
    tiff_rgba::rgba_version()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rust_api_version() {
        assert_eq!(rust_api_version(), "4.7.2");
    }
}
