//! TIFF I/O streams, headers, IFD parsing/writing, geometry, and extensible tag registry.

/// Smoke check confirming linkage with `tiff-core`.
pub fn io_version() -> &'static str {
    tiff_core::core_version()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_io_version() {
        assert_eq!(io_version(), "4.7.2");
    }
}
