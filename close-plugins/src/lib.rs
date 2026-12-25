//! Close-Code built-in plugins

pub mod host;
pub mod manager;
pub mod bridges;
pub mod sign;
pub mod tool;
/// Service-tree plugins: MCP client service and installed-plugin inventory.
pub mod services;
pub mod provenance;
pub mod registry;
pub mod market;

pub use host::{CallContext, HostState};
pub use manager::{PluginId, PluginManifest, PluginManager, LoadedPlugin};
pub use tool::WasmPluginTool;
pub use market::{load_index, parse_market_index, search, InstallOptions, MarketError, MarketQuery, MarketSort};
pub use provenance::{MAX_INDEX_BYTES, MAX_PACKAGE_BYTES};
pub use registry::{ExtensionRegistry, InstalledRecord};

/// The unified user plugin directory: `~/.close-code/plugins/`.
///
/// (Native `self_evolve` cdylibs stay in `~/.close-code/tools/` — I3 — so the
/// two mechanisms never collide.)
pub fn plugins_dir() -> std::path::PathBuf {
    close_core::config::Config::user_data_dir().join("plugins")
}
