//! Distribution crate metadata.
//!
//! Packaging is implemented by `scripts/` and `close-app`; this crate only keeps
//! the shared distribution version aligned with the workspace release.

pub const DIST_VERSION: &str = env!("CARGO_PKG_VERSION");
