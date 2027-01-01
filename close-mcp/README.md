# close-mcp -- MCP protocol (owns "connecting to external MCP servers")

MCP client (stdio and SSE transports) + standalone server (`src/bin/`), so external MCP tools
appear in the tool list as `mcp__<server>__<tool>`.

> Parent guide: `../AGENT_ATLAS.md`

- `src/`: client implementation (connect, handshake, list tools, call, timeouts and error mapping) and the server side
- `src/bin/`: the `close-mcp` executable (collected into `close-app/resources/cli/`)
- `tests/`: protocol-level tests

Note: the tool name format `mcp__<server>__<tool>` is an external contract and must not change; tools must not appear in the list while disconnected.

```bash
cargo test -p close-mcp
```
