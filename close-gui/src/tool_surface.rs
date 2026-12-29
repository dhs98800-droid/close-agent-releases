//! One tool surface for the desktop runtime, the CLI and the TUI.
//!
//! Before v3.1.1 the GUI's `build_tools` added `recall`, the Close orchestration
//! tools, the bridge tools, MCP servers, WASM plugins and the five `bg_*`
//! background-job tools on its own. The CLI (`close tools`, `close ask`) and
//! the TUI worker registered only the built-ins and persisted tools, so the
//! same agent had a different tool list depending on which front end you
//! opened — and `close tools` could not even name `bg_start` or `recall`.
//!
//! Everything that belongs to the agent's callable surface now registers HERE,
//! once. All three front ends call [`register_shared_tools`] (the GUI through
//! `runtime::build_tools`, the CLI through `close_cli::shared`), so the tool
//! names, descriptions and parameter schemas are the same bytes everywhere.

use std::sync::Arc;

use close_core::provider::ProviderRegistry;
use close_core::tool::ToolRegistry;

use crate::state::ServerState;

/// Register the complete agent tool surface on `reg`.
///
/// Order matters only for documentation/tool-index generation:
///   1. built-ins + persisted self-evolved tools
///   2. `recall` (retrieval memory over the shared SQLite FTS index)
///   3. Close orchestration tools (`close_plan`, `close_dispatch`, `close_status`)
///   4. bridge plugins (LSP / MCP thin bridges)
///   5. configured MCP servers (failures are logged, never fatal)
///   6. signed WASM user plugins (`plugin__<id>`)
///   7. the five background-job tools (`bg_start/read/append/stop/list`)
///   8. regenerate `tool_docs` so the prompt index and `tool_help` see them all
///
/// `tools` is the same registry wrapped in an `Arc<RwLock<_>>`: the background
/// job runner needs to look up other tools (for `kind=proc`) on the shared
/// registry rather than on a private copy.
pub fn register_shared_tools(
    reg: &ToolRegistry,
    state: Arc<ServerState>,
    tools: Arc<parking_lot::RwLock<ToolRegistry>>,
    providers: Arc<ProviderRegistry>,
) {
    // v3.2: ecosystem tools (fork_agent, delegate_external_agent and fallback
    // document_* wrappers) are registered FIRST so the built-in document kit
    // from tools-parity stays the canonical document_* implementation on the
    // shared registry (register_builtins overwrites the same names).
    close_core::ecosystem::register_ecosystem_tools(reg);
    close_core::tools::register_builtins(reg);
    let _ = close_core::tools::load_persisted_tools(reg);
    register_recall_tool(reg, state.clone());
    // v3.1.2: shared long-term memory tools (memory_write/search/list/delete)
    // over the one durable store that also feeds the GUI panel, the CLI and
    // the prompt digest.
    match close_core::memory_store::shared_store() {
        Ok(store) => {
            let st = state.clone();
            let ctx = close_core::memory_tools::MemoryToolContext::new(store)
                .with_session(move || st.active_session_id());
            close_core::memory_tools::register_memory_tools(reg, ctx);
        }
        Err(e) => tracing::warn!(error = %e, "memory store unavailable; memory_* tools not registered"),
    }
    // v1.5.0: Close's orchestration tools (close_plan / close_dispatch /
    // close_status). They resolve their owner through a per-turn thread-local.
    crate::close_ops::register_tools(reg, state.clone());
    // T1-2: example bridge plugins (thin wrappers over close-lsp / close-mcp).
    close_plugins::bridges::register_bridges(reg);
    // W1: configured MCP servers are registered by the `service-mcp` plugin
    // (close_plugins::services) in build_shared_registry via the service tree.
    // Replacing the `tools` service binding makes that plugin reload against
    // the live registry; failures are reported per server, never fatal. When
    // the tools service cannot be installed, build_shared_registry falls back
    // to a direct close_mcp::register_from_config on this same registry.
    // W3: load WASM plugins from ~/.close-code/plugins/ and register each as
    // a callable tool `plugin__<id>` (capability-gated, not sandbox-approval).
    match close_plugins::PluginManager::user() {
        Ok(mgr) => {
            let mgr = std::sync::Arc::new(mgr);
            match mgr.load_user_plugins() {
                Ok(ids) if !ids.is_empty() => {
                    let registry = close_plugins::ExtensionRegistry::load();
                    let disabled: Vec<String> = registry
                        .installed
                        .values()
                        .filter(|r| !r.enabled)
                        .map(|r| r.id.clone())
                        .collect();
                    let mut registered = 0usize;
                    for id in &ids {
                        if disabled.iter().any(|d| d == id.as_str()) {
                            continue;
                        }
                        // P2-7: empty allowed_dirs is fail-closed in the host, so hand
                        // plugins the workspace roots the panel itself may read.
                        let plugin_roots = state.workspace.roots.lock().clone();
                        let ctx = close_plugins::CallContext::trusted(plugin_roots);
                        reg.register(close_plugins::WasmPluginTool::new(id.clone(), mgr.clone(), ctx));
                        registered += 1;
                    }
                    let _ = registered;
                    tracing::info!(plugins = ids.len(), "wasm plugins registered");
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "failed to load wasm plugins"),
            }
        }
        Err(e) => tracing::warn!(error = %e, "plugin manager init failed"),
    }
    // v1.0.123: background-job tools live in close-gui (they need the SQLite
    // store for bg_jobs). They are registered on the same registry as every
    // other tool so CLI/TUI/GUI all see them.
    crate::jobs::register_job_tools(reg, state.clone(), Arc::clone(&tools), providers.clone());
    // v3.1.2: install the workflow host + bg_jobs sink for the automation tools.
    crate::automation::install_workflow_runtime(state.clone(), providers, Arc::clone(&tools));
    // v3.2: merge [tools] allow/deny/ask lists into the registry guard table.
    if let Ok(cfg) = close_core::config::Config::load_user_config() {
        reg.merge_guard_config(
            &cfg.tools.allow_tools,
            &cfg.tools.deny_tools,
            &cfg.tools.ask_tools,
        );
    }
    // v3.2: install the durable SQLite session-query provider shared by GUI
    // and CLI (both build their registry through this function).
    close_core::session_query::set_provider(Some(Arc::new(
        crate::session_provider::DbSessionQuery::new(state.db.clone()),
    )));
    // v3.2: persist presented deliverables and push an SSE event for the web
    // UI. The listener is process-wide and replaced by the newest host state.
    {
        let st = state.clone();
        close_core::deliverables::set_listener(Some(Arc::new(
            move |record: &close_core::deliverables::DeliverableRecord| {
                for f in &record.files {
                    if let Err(e) = st.db.add_presented_deliverable(
                        &record.session_id,
                        record.turn as i64,
                        &record.call_id,
                        &f.path,
                        f.description.as_deref().unwrap_or(""),
                        f.bytes as i64,
                        &record.created_at,
                    ) {
                        tracing::warn!(error = %e, "failed to persist presented deliverable");
                    }
                }
                st.broadcast(crate::events::AgentEvent::DeliverablesPresented {
                    session_id: record.session_id.clone(),
                    turn: record.turn,
                    call_id: record.call_id.clone(),
                    files: record.files.clone(),
                });
            },
        )));
    }
    // One final render so dynamic tools (persisted, recall, MCP, plugins,
    // bg_*) are documented alongside the built-ins.
    close_core::tool_docs::set_from_registry(reg);
}

/// Build a fresh shared registry for `state` / `providers`.
///
/// The GUI runtime, `close tools`, `close ask` and the TUI worker all go
/// through this function, which is what makes `tool_names_equal` true by
/// construction instead of by memory.
pub fn build_shared_registry(
    state: Arc<ServerState>,
    providers: Arc<ProviderRegistry>,
) -> Arc<parking_lot::RwLock<ToolRegistry>> {
    // v5.0.0: when close-cli registered a local Close runtime factory, install
    // it here so close_plan/close_dispatch/close_stop work in CLI/TUI process
    // without a GUI. In the GUI process no factory is registered and the
    // runtime worker (command_tx) stays the only backend.
    crate::close_ops::ensure_local_runtime();
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    {
        let reg = tools.read();
        register_shared_tools(&reg, state, Arc::clone(&tools), providers.clone());
    }
    // Wire the live registries into the service tree. Replacing the `provider`
    // / `tools` service bindings updates the status panels and reloads
    // dependents — the MCP plugin requires `tools`, so mounting it after the
    // tools replacement registers every configured MCP server's tools into this
    // exact registry through an effect (and withdraws them when unloaded).
    let rt = close_core::services::ensure_global();
    if let Err(e) = rt.install_providers(providers) {
        tracing::warn!(error = %e, "failed to install provider service");
    }
    match rt.install_tools(Arc::clone(&tools)) {
        Ok(_) => {
            close_plugins::services::ensure_services(rt);
            // If the profile disabled service-tools/service-mcp, those plugins
            // stay unmounted by design; `rt.snapshot_json()` shows the rows.
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to install tools service; registering MCP directly");
            for r in close_mcp::register_from_config(&tools.read()) {
                if r.ok {
                    tracing::info!(server = %r.name, tools = r.tools, "mcp server ready");
                } else {
                    tracing::warn!(server = %r.name, error = ?r.error, "mcp server unavailable");
                }
            }
        }
    }
    // Re-render after service-mcp registered its tools so the prompt index and
    // tool_help see the complete surface.
    close_core::tool_docs::set_from_registry(&tools.read());
    tools
}

/// P12 task 2: register the `recall` tool for retrieval memory. It queries the
/// session's FTS5 index (bm25) and returns top-k snippets with role + timestamp.
fn register_recall_tool(registry: &ToolRegistry, state: Arc<ServerState>) {
    use close_core::tool::{int_param, object_schema, str_param, FnTool, ToolSpec};
    registry.register(FnTool::new(
        ToolSpec {
            name: "recall".into(),
            description: "Search ARCHIVED earlier conversation in this session for details (retrieval memory). Use when the current context no longer contains old facts. Returns top-k snippets with role and timestamp.".into(),
            parameters: object_schema(
                vec!["query"],
                serde_json::json!({
                    "query": str_param("Search keywords / phrase"),
                    "k": int_param("Number of results to return (default 5)")
                }),
            ),
        },
        move |args| {
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let k = args.get("k").and_then(|v| v.as_u64()).unwrap_or(5).max(1).min(20) as usize;
            // v3.0.6 (I-10): recall must search THIS turn's conversation.
            let session = crate::runtime::recall_session(
                crate::close_ops::current_turn_session(),
                || state.active_session_id(),
            );
            if session.is_empty() {
                return Ok("(no active session)".to_string());
            }
            match state.db.recall(&session, &query, k) {
                Ok(mut hits) => {
                    // P25 task 5: cross-session recall —when the current
                    // session alone cannot fill k hits, top up with compaction
                    // summaries / hits from other sessions.
                    let mut fill: Vec<crate::db::RecallHit> = Vec::new();
                    if hits.len() < k {
                        if let Ok(extra) = state.db.recall_cross_session(&query, k - hits.len()) {
                            fill = extra
                                .into_iter()
                                .filter(|e| !hits.iter().any(|h| h.ts == e.ts && h.snippet == e.snippet))
                                .collect();
                        }
                    }
                    hits.extend(fill);
                    if hits.is_empty() {
                        return Ok("(no archived matches)".to_string());
                    }
                    let lines: Vec<String> = hits
                        .iter()
                        .enumerate()
                        .map(|(i, h)| {
                            let snippet = h.snippet.chars().take(300).collect::<String>();
                            format!("[{}] role={} ts={}\n{}", i + 1, h.role, h.ts, snippet)
                        })
                        .collect();
                    Ok(lines.join("\n"))
                }
                Err(e) => Ok(format!("recall error: {e}")),
            }
        },
    ));
}
