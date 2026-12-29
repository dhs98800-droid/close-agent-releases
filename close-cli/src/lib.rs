//! Close-Code CLI library
#![recursion_limit = "1024"]

pub const CLI_NAME: &str = "close";
pub const CLI_VERSION: &str = env!("CARGO_PKG_VERSION");

/// v3.2: terminal/CLI localisation (nine locales, en fallback).
pub mod i18n;

// v2.2: the CLI's half of the close-app-server protocol. It lives in the library
// so the binary and future integrations share one client instead of two copies.
pub mod app_client;
/// v3.1.1: shared headless runtime + tool surface for CLI/TUI==GUI.
pub mod shared;
/// v3.2: structured output schema validation for `close ask --output-schema`.
pub mod schema;
/// v3.2: shared headless turn engine used by ask / serve / sdk / acp.
pub mod headless;
/// v3.2: newline-delimited JSON-RPC 2.0 stdio server shared by sdk and acp.
pub mod jsonrpc;
/// v3.2: `close sdk` JSON-RPC runtime for the TS/Python SDKs.
pub mod sdk_server;
/// v3.2: `close acp` Agent Client Protocol server over stdio.
pub mod acp_server;
/// v3.2: `close serve` close-app-server daemon.
pub mod serve_cmd;
/// v3.2: `close web` browser Web UI on the shared desktop backend.
pub mod web_cmd;
/// v3.0 R6-C: the one row renderer both front ends call.
pub mod tool_row;
/// v5.0.0: Atelier — the local Super Agent paradigm (plan, fan-out, verify, fold, persist).
pub mod super_agent;
/// v5.0.0: GUI-free local Close runtime (dispatch, settle, review, summary).
pub mod close_local;
