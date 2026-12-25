# MCP and LSP integrations

Close acts as both an MCP client and an MCP server, and uses LSP for symbol
queries with a text-search fallback.

## MCP

- `close-mcp/src/client.rs` connects to configured stdio/SSE MCP servers;
  their tools appear in the shared tool surface as `mcp__<server>__<tool>`
  (namespace logic in `namespace.rs`).
- `close-mcp/src/server.rs` exposes Close's own tools to external agents;
  `close mcp serve` starts it.
- `jsonrpc.rs`, `session.rs`, `protocol.rs` and `transport/` implement the
  JSON-RPC framing, sessions and transports.
- `close mcp list` shows configured servers.

## LSP

- `close-lsp/src/lib.rs` implements the client. Symbol queries are LSP-first
  with a single-query timeout of 5 seconds, then fall back to text search when
  the server is slow or unavailable. `CLOSE_LSP=0` disables LSP entirely.
- `find_symbol` and `find_references` in `close-core/src/tools/grep_files.rs`
  are the tool-level entry points.

## Tests

- `close-mcp` tests cover protocol framing, namespace escaping, session
  lifecycle and the server tool surface; mock binaries live under `src/bin/`.
- `close-lsp` tests cover fallback timing and response parsing;
  `close-core/tests/lsp_consistency.rs` checks consistency with the text
  fallback, and `close-core/tests/v221_mcp_tools.rs` exercises MCP tools through
  the kernel.
