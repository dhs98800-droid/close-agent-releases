//! Close-Code Runtime
//!
//! Combines the microkernel with core services to form the full runtime.

pub mod bootstrap;
pub mod runtime;

pub use bootstrap::{bootstrap, bootstrap_default, BootstrapConfig};
pub use runtime::{Runtime, RuntimeHealth};
