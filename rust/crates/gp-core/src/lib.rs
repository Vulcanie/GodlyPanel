//! Shared types for the GodlyPanel daemon: errors, paths, config.

pub mod config;
pub mod error;
pub mod paths;

/// The panel version this build reports. Matches `package.json` once S3 wires it up.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_set() {
        assert!(!VERSION.is_empty());
    }
}
