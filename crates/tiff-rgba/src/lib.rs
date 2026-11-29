//! TIFF RGBA image decoding pipeline (`TIFFRGBAImage` equivalent).

/// Smoke check confirming linkage with `tiff-codecs`.
pub fn rgba_version() -> &'static str {
    tiff_codecs::codecs_version()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rgba_version() {
        assert_eq!(rgba_version(), "4.7.2");
    }
}
