//! The CLI/TUI's half of the shared agent runtime.
//!
//! `close tools`, `close ask` and the interactive TUI register exactly the same
//! tool surface as the desktop app: `bg_start/read/append/stop/list`, `recall`,
//! the Close orchestration tools, bridge plugins, configured MCP servers and
//! WASM plugins. The registration itself lives in
//! `close_gui::tool_surface::register_shared_tools`; this module only supplies
//! the headless `ServerState` (same SQLite store, no web-server startup side
//! effects) and the provider registry.

use std::sync::Arc;

use close_core::provider::ProviderRegistry;
use close_core::tool::ToolRegistry;
use close_gui::db::Db;
use close_gui::state::ServerState;

/// Open the same local SQLite store the desktop app uses and wrap it in a
/// headless state.
pub fn open_headless_state() -> anyhow::Result<Arc<ServerState>> {
    let db = Db::open().map_err(|e| {
        anyhow::anyhow!(
            "could not open the local database ({}): {e}",
            close_core::journal::data_root().join("close.db").display()
        )
    })?;
    Ok(Arc::new(ServerState::headless(db)))
}

/// Wrap an already-opened database (tests, or a caller that already resolved a
/// session) in a headless state.
pub fn state_from_db(db: Db) -> Arc<ServerState> {
    Arc::new(ServerState::headless(db))
}

/// Build the full shared tool registry for `state`.
pub fn build_registry(
    state: Arc<ServerState>,
    providers: Arc<ProviderRegistry>,
) -> Arc<parking_lot::RwLock<ToolRegistry>> {
    // v5.0.0: register the local Close runtime factory before the shared tool
    // surface is built; build_shared_registry installs it so close_plan /
    // close_dispatch / close_stop work in the CLI and TUI without a GUI.
    crate::close_local::register_factory();
    let registry = close_gui::tool_surface::build_shared_registry(state, providers);
    // v5.3.0: on the terminal, `close_stop` also stops the Atelier mission
    // behind the conversation.
    wrap_close_stop(&registry);
    registry
}

/// v5.3.0: make the model-visible `close_stop` stop the Atelier mission too.
///
/// The shared surface registers `close_stop` from the desktop app, where it
/// stops the dispatched tasks of the conversation's Close item. An Atelier
/// mission is not one of those tasks: it keeps forging contracts in its own
/// driver process until the ledger says otherwise. The terminal wraps the
/// tool so that one stop reaches both.
///
/// The desktop app builds its own registry and still needs the same wrap -
/// see the interface note in the 5.3.0 changelog.
fn wrap_close_stop(registry: &Arc<parking_lot::RwLock<ToolRegistry>>) {
    let Some(inner) = registry.read().tool("close_stop") else {
        return;
    };
    let inner_spec = inner.spec();
    let spec = close_core::tool::ToolSpec {
        name: inner_spec.name.clone(),
        description: "Close only: stop every dispatched task of this conversation's item and the Atelier mission behind this conversation. Cancels queued and running tasks, stops the mission, and returns what was stopped.".into(),
        parameters: inner_spec.parameters.clone(),
    };
    registry.write().register(CloseStopWithMission { inner, spec });
}

/// The wrapped `close_stop`: the shared tool first, then the mission.
struct CloseStopWithMission {
    inner: Arc<dyn close_core::tool::Tool>,
    spec: close_core::tool::ToolSpec,
}

impl close_core::tool::Tool for CloseStopWithMission {
    fn spec(&self) -> close_core::tool::ToolSpec {
        self.spec.clone()
    }

    fn run(&self, args: close_core::tool::ToolArgs) -> anyhow::Result<close_core::tool::ToolOutput> {
        let out = self.inner.run(args)?;
        let session = close_gui::close_ops::current_turn_session();
        let note = match close_core::atelier::stop_session_mission(&session, "stopped by close_stop") {
            Ok(ids) if !ids.is_empty() => {
                format!("\nAtelier mission {} stopped.", ids.join(", "))
            }
            Ok(_) => String::new(),
            Err(e) => format!("\nThe Atelier mission could not be stopped: {e}"),
        };
        Ok(format!("{out}{note}"))
    }
}

/// Build the registry used by `close tools`: the surface is identical to a
/// live run; only the provider registry is empty because no model call is made
/// while listing.
pub fn listing_registry() -> anyhow::Result<Arc<parking_lot::RwLock<ToolRegistry>>> {
    let state = match open_headless_state() {
        Ok(s) => s,
        Err(e) => {
            // Listing tools must still work when the user's data directory is
            // read-only or the database is damaged: fall back to a throwaway
            // database so the SAME surface can be printed (and the warning is
            // visible on stderr via the command's own error path only if even
            // this fails).
            let dir = std::env::temp_dir().join(format!("close-tools-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let db = close_gui::db::Db::open_at(&dir.join("list.db")).map_err(|_| e)?;
            state_from_db(db)
        }
    };
    Ok(build_registry(state, Arc::new(ProviderRegistry::new())))
}
