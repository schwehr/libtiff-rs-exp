//! Core TIFF constants, checked arithmetic, byte-swapping, color math, and allocation limits.

/// Returns the crate version string for smoke testing Stage 0 scaffolding.
pub fn core_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_core_version() {
        assert_eq!(core_version(), "4.7.2");
    }
}
