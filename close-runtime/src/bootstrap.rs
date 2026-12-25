//! Runtime bootstrap sequence

use close_microkernel::{Kernel, KernelConfig};
use std::path::PathBuf;
use crate::runtime::Runtime;

/// Bootstrap configuration
#[derive(Debug, Clone)]
pub struct BootstrapConfig {
    pub kernel: KernelConfig,
    pub spawn_demo_tasks: bool,
    pub plugin_dir: PathBuf,
}

impl Default for BootstrapConfig {
    fn default() -> Self {
        Self {
            kernel: KernelConfig::default(),
            spawn_demo_tasks: true,
            // W3.0: never depend on the process CWD (the app may start from any
            // directory). Plugins live in the app data dir (~/.close-code/plugins).
            plugin_dir: close_core::config::Config::user_data_dir().join("plugins"),
        }
    }
}

/// Start the runtime: init kernel → optional demo tasks → load plugins → mark boot complete
pub fn bootstrap(config: BootstrapConfig) -> anyhow::Result<Runtime> {
    tracing::info!(max_tasks = config.kernel.max_tasks, "Bootstrapping runtime");

    let kernel = Kernel::new(config.kernel)?;
    let mut runtime = Runtime::new(kernel, config.plugin_dir.clone())?;

    if config.spawn_demo_tasks {
        runtime.kernel().spawn("kernel-heartbeat".to_string(), || {})?;
        runtime.kernel().spawn("ipc-router".to_string(), || {})?;
        tracing::debug!("Demo tasks spawned");
    }

    let loaded = runtime.plugins().load_all()?;
    if !loaded.is_empty() {
        tracing::info!(count = loaded.len(), "Plugins loaded from {}", config.plugin_dir.display());
    }

    runtime.mark_boot_complete();
    tracing::info!(boot_ms = runtime.health().boot_elapsed_ms, "Runtime ready");
    Ok(runtime)
}

/// Convenience: bootstrap with defaults
pub fn bootstrap_default() -> anyhow::Result<Runtime> {
    bootstrap(BootstrapConfig::default())
}
