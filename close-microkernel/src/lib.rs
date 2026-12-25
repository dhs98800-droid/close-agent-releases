//! Close-Code Microkernel
//!
//! Minimal kernel providing:
//! - Capability-based security
//! - Zero-copy IPC
//! - Cooperative scheduler
//! - Platform abstraction
//! - Service registry, typed events, reversible effects and plugin lifecycle
//!   (the Cordis-style composition layer that hosts the replaceable services)

//#![deny(unsafe_code)]

pub mod kernel;
pub mod syscall;
pub mod capability;
pub mod ipc;
pub mod scheduler;
pub mod platform;
// Service composition layer (reference Cordis parity).
pub mod contracts;
pub mod effect;
pub mod events;
pub mod plugin;
pub mod service;

/// Kernel version
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use kernel::{Kernel, Task, TaskId, ObjId, KernelConfig};
pub use syscall::{Syscall, syscall};
pub use capability::{Capability, CapTable, CapRights, CapSlot, cap_tags};
pub use ipc::{Chan, ChanId, Message};
pub use kernel::TaskState;
pub use scheduler::{Scheduler, Priority};
pub use platform::{Platform, FileSystem, Process, Network, Time, Crypto, Random};
pub use contracts::{
    ApprovalService, McpServerStatus, McpService, PluginInventoryEntry, PluginInventoryService,
    ProviderService, SandboxService, StorageService, ToolRegistryService, APPROVAL_SERVICE,
    MCP_SERVICE, PLUGINS_SERVICE, PROVIDER_SERVICE, SANDBOX_SERVICE, STORAGE_SERVICE,
    TOOLS_SERVICE,
};
pub use effect::{DisposeReport, Disposer, EffectError, EffectHandle, EffectInfo, EffectScope};
pub use events::{BailKey, EventBus, EventError, EventKey, EventSubscription, WaterfallKey};
pub use plugin::{
    HostEvent, HostSnapshot, MountAllReport, PluginContext, PluginDefinition, PluginInfo,
    PluginSpec, PluginState, PluginStateEvent, ServiceChangeEvent, ServiceHandle, ServiceHost,
    ServiceRemovedEvent, UnmountReport, PLUGIN_STATE_EVENT, SERVICE_REGISTERED_EVENT,
    SERVICE_REMOVED_EVENT,
};
pub use service::{
    ServiceChange, ServiceError, ServiceInfo, ServiceKey, ServiceRef, ServiceRegistry,
};

/// Initialize kernel (must be called first)
pub fn init(config: KernelConfig) -> anyhow::Result<Kernel> {
    Kernel::new(config)
}
