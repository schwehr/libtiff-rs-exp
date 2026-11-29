//! TIFF compression codecs, predictors, and strip/tile/scanline I/O pipeline.

/// Smoke check confirming linkage with `tiff-io`.
pub fn codecs_version() -> &'static str {
    tiff_io::io_version()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_codecs_version() {
        assert_eq!(codecs_version(), "4.7.2");
    }
}
