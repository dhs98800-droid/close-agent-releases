//! Standalone MCP stdio server: exposes Close's built-in tools to external
//! MCP clients (a desktop MCP host, IDE agents, custom hosts).
//!
//! Usage:
//!   close-mcp            # stdio (default; same as --stdio)
//!   close-mcp --stdio
//!
//! Protocol messages go to stdout; all diagnostics go to stderr. Configure an
//! MCP client with this executable and no arguments. This binary is shipped
//! next to the app (`close-cli/close-mcp`), independent of the GUI, so writing
//! an MCP module never requires rebuilding or embedding Close itself.

use std::sync::Arc;

use close_core::tool::ToolRegistry;
use close_core::tools::register_builtins;

fn main() -> anyhow::Result<()> {
    let mut stdio = true;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--stdio" | "stdio" => stdio = true,
            "--version" | "-V" => {
                println!("close-mcp {}", close_core::CORE_VERSION);
                return Ok(());
            }
            "--help" | "-h" => {
                eprintln!(
                    "close-mcp {} - Model Context Protocol stdio server\n\n\
                     Usage: close-mcp [--stdio]\n\n\
                     Exposes Close Agent's built-in tools over MCP JSON-RPC 2.0.\n\
                     stdout carries protocol frames; stderr carries logs.",
                    close_core::CORE_VERSION
                );
                return Ok(());
            }
            other => {
                eprintln!("close-mcp: unknown argument '{other}' (try --help)");
                std::process::exit(2);
            }
        }
    }
    if !stdio {
        eprintln!("close-mcp: only the stdio transport is supported");
        std::process::exit(2);
    }

    let registry = ToolRegistry::new();
    register_builtins(&registry);
    close_mcp::server::run_stdio(Arc::new(registry))
}
