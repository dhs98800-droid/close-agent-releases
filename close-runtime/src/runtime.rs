//! Runtime handle - combines kernel and services

use close_core::services::ServiceRuntime;
use close_microkernel::{Kernel, KernelConfig};
use close_plugins::PluginManager;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

/// How many scheduler workers a runtime starts.
///
/// Two is the historical demo count and enough for the kernel's own bookkeeping
/// tasks; it is not a tuning knob (there is no config field for it).
const DEFAULT_WORKERS: usize = 2;

/// Complete runtime instance
pub struct Runtime {
    /// Boot time measurement
    pub boot_elapsed: std::time::Duration,
    /// Kernel instance
    kernel: Arc<Kernel>,
    /// Plugin manager
    plugins: PluginManager,
    /// Service tree hosted on the kernel's service host (base + MCP +
    /// inventory plugins, live provider/tool/storage/approval services).
    services: Arc<ServiceRuntime>,
    /// Boot timestamp
    boot_time: Instant,
}

impl Runtime {
    /// Create a runtime from an initialized kernel
    pub fn new(kernel: Kernel, plugin_dir: PathBuf) -> anyhow::Result<Self> {
        let boot_time = Instant::now();
        // KRN-006: without workers nothing ever executes. The kernel used to be
        // created here with its queue empty of consumers, so `kernel tasks N`
        // counted tasks that would never run and every spawn was a no-op.
        // Starting them here means no construction path can forget.
        kernel.scheduler().start_workers(DEFAULT_WORKERS);
        let kernel = Arc::new(kernel);
        // Service tree: the base plugins mount onto the kernel's own service
        // host via ServiceRuntime::new_on_host, then close-plugins adds the
        // MCP and plugin-inventory plugins.
        let services = ServiceRuntime::new_on_host(kernel.services().clone());
        close_plugins::services::ensure_services(&services);
        Ok(Self {
            boot_elapsed: std::time::Duration::ZERO,
            kernel,
            plugins: PluginManager::new(plugin_dir)?,
            services,
            boot_time,
        })
    }

    /// Mark boot as complete
    pub fn mark_boot_complete(&mut self) {
        self.boot_elapsed = self.boot_time.elapsed();
    }

    /// Get kernel reference
    pub fn kernel(&self) -> &Kernel {
        &self.kernel
    }

    /// Get plugin manager reference
    pub fn plugins(&self) -> &PluginManager {
        &self.plugins
    }

    /// Get the service tree runtime (services + service plugins).
    pub fn services(&self) -> &Arc<ServiceRuntime> {
        &self.services
    }

    /// Report runtime health
    pub fn health(&self) -> RuntimeHealth {
        RuntimeHealth {
            kernel_tasks: self.kernel.task_count(),
            plugins: self.plugins.count(),
            boot_elapsed_ms: self.boot_elapsed.as_millis() as u64,
            uptime_ms: self.boot_time.elapsed().as_millis() as u64,
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // Workers are threads: stop them with the runtime. `join_workers` is
        // bounded (it drains for at most ~2 s), so shutting a runtime down cannot
        // hang a test or the process exit on a task that never finishes.
        self.kernel.scheduler().join_workers();
    }
}

/// Runtime health snapshot
#[derive(Debug, Clone)]
pub struct RuntimeHealth {
    pub kernel_tasks: usize,
    pub plugins: usize,
    pub boot_elapsed_ms: u64,
    pub uptime_ms: u64,
}

/// Bootstrap a runtime with default config
pub fn bootstrap_default() -> anyhow::Result<Runtime> {
    let kernel = Kernel::new(KernelConfig::default())?;
    // W3.0: the app data dir, not the process CWD.
    let plugin_dir = close_core::config::Config::user_data_dir().join("plugins");
    let mut runtime = Runtime::new(kernel, plugin_dir)?;

    // Spawn a couple of demonstration tasks
    let _t1 = runtime.kernel().spawn("kernel-heartbeat".to_string(), || {})?;
    let _t2 = runtime.kernel().spawn("ipc-router".to_string(), || {})?;

    // Load any plugins present in the plugins directory
    runtime.plugins().load_all()?;

    runtime.mark_boot_complete();
    Ok(runtime)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wait until the kernel's live task count reaches `want` (or give up).
    fn wait_for_tasks(runtime: &Runtime, want: usize, within: std::time::Duration) -> usize {
        let deadline = Instant::now() + within;
        loop {
            let now = runtime.health().kernel_tasks;
            if now == want || Instant::now() >= deadline {
                return now;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn runtime_boots_and_reports_health() {
        let runtime = bootstrap_default().unwrap();
        let health = runtime.health();
        assert!(health.boot_elapsed_ms < 1000, "boot too slow: {}ms", health.boot_elapsed_ms);
        // KRN-006: the demo tasks FINISH. The old assertion demanded
        // `kernel_tasks >= 2`, i.e. it required the tasks to be stranded in a
        // queue no worker ever read - the bug, asserted as health.
        let left = wait_for_tasks(&runtime, 0, std::time::Duration::from_secs(2));
        assert_eq!(left, 0, "the demo tasks must run and finish, {left} stayed queued");
    }

    #[test]
    fn kernel_accessible_from_runtime() {
        let runtime = bootstrap_default().unwrap();
        // KRN-006: the count is the LIVE set, so the two demo tasks leave it once
        // they run. `a_spawned_task_executes` is the liveness guard; this one pins
        // what the number means. (It used to be `assert!(count <= 2)`, which no
        // amount of breakage could fail.)
        assert_eq!(
            wait_for_tasks(&runtime, 0, std::time::Duration::from_secs(2)),
            0,
            "demo tasks are still counted after they finished"
        );
        // The accessor still works after they are gone.
        assert_eq!(runtime.kernel().task_count(), 0);
    }

    /// KRN-006: a task body actually executes.
    #[test]
    fn a_spawned_task_executes() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let runtime = bootstrap_default().unwrap();
        let ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        runtime.kernel().spawn("krn006-probe".to_string(), move || flag.store(true, Ordering::SeqCst)).unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        while !ran.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(ran.load(Ordering::SeqCst), "a spawned task never ran: no scheduler worker (KRN-006)");
    }

    #[test]
    fn plugin_manager_accessible() {
        let runtime = bootstrap_default().unwrap();
        assert_eq!(runtime.plugins().count(), 0);
    }
}
