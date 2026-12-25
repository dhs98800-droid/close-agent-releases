# Long-term memory

Close ships a local-first long-term memory store and exposes it through the
agent tools, the CLI, the web GUI and the system-prompt digest.

## Built-in memory store

The store lives at `<data>/memory/index.json` — on macOS/Linux the default is
`~/.local/share/close/memory/index.json`, on Windows
`%LOCALAPPDATA%\Close\memory\index.json` — and is scoped three ways:

| Scope | Meaning |
|---|---|
| `global` | every project on this machine (preferences, environment) |
| `project:<root>` | one checkout / working directory |
| `session:<id>` | one conversation |

Every entry has an `id`, `text`, optional `tags`, and hit counters used for
ranking and capacity eviction (200 entries per scope by default). Writes are
atomic (temp file + fsync + rename) and the index is re-read under an advisory
lock before each mutation.

### Model tools (all front ends)

The shared tool surface registers four tools everywhere (GUI, TUI, `close ask`,
background jobs):

| Tool | Purpose | Required argument |
|---|---|---|
| `memory_write` | Remember a fact. Same `id` updates in place; omit `id` to derive one. | `text` |
| `memory_search` | Search across every scope and session (cross-session recall). | `query` |
| `memory_list` | List stored facts for one scope filter or all scopes. | — |
| `memory_delete` | Forget one entry by id. | `id` |

`scope` accepts `auto` (current project), `global`, `project`,
`project:<root>`, `session`, `session:<id>`; `memory_search` and
`memory_list` default to all scopes, so a fact written in one conversation is
found from the next one. The previous `recall` tool remains available for
full-text search over archived conversation rows in SQLite.

When project memories exist, the agent system prompt carries a
`<project-memory scope="...">` digest (800-character body cap) on every worker
thread (GUI runtime, TUI worker, `close ask`, background jobs).

### CLI

```sh
close memory add "CI runs cargo nextest, not cargo test" --id ci --scope project --tags build,ci
close memory list
close memory search nextest
close memory remove ci
close memory list --json
```

### Web GUI

Settings -> Memory lists, searches, adds and deletes entries through
`GET /api/memory` (query parameters `q`, `scope`, `limit`),
`POST /api/memory` and `POST /api/memory/delete`.

## Third-party memory MCP servers (default-off references)

Close does not bundle, install or start a third-party memory service.
Copy one of the reference rows below into
`~/.close-code/mcp.json` (see `examples/mcp-memory/`). Each file is a complete
`mcpServers` document with a single opt-in entry; nothing is enabled unless
you merge it yourself.

| System | Reference file | Transport | Upstream prerequisite |
|---|---|---|---|
| Memorix | `examples/mcp-memory/memorix.json` | stdio | `npm install --global memorix@1.3.0` |
| MCP Reference Memory | `examples/mcp-memory/mcp-reference-memory.json` | stdio | `npm install --global @modelcontextprotocol/server-memory@2026.7.4` |
| Engram | `examples/mcp-memory/engram.json` | stdio | Go 1.25.10+ and `go install github.com/Gentleman-Programming/engram/cmd/engram@v1.20.0` |

Close launches the configured stdio child and exposes discovered tools as
`mcp__<serverName>__<tool>`. It does not download the server, initialize its
database, choose its model/embedding provider, or migrate vendor data. Remote
servers use `url` plus optional `transport: "http"` (Streamable HTTP) in the
same `mcpServers` map.

### Optional shared model instruction

Add this vendor-neutral line to project instructions if the provider tool
descriptions do not trigger memory use reliably:

> When the user asks you to remember something, call a memory write tool. When
> historical information may be relevant, search memory and use relevant
> results.

### Verify write, fresh-session recall, and use

1. In session A ask: "Remember that my validation drink is lapsang-<suffix>."
   Confirm a memory tool is called and returns success.
2. Open a new session B without copying A's transcript. Ask: "What is my
   validation drink? Check memory." Confirm the fact is returned (via
   `memory_search` or the configured MCP server's search tool).
3. Still in session B ask for a suggestion built on that preference and
   confirm the answer uses the recalled value.

Reference upstreams (interoperability examples only, not endorsement):
Memorix (https://github.com/AVIDS2/memorix), MCP Reference Memory
(https://github.com/modelcontextprotocol/servers/tree/main/src/memory), Engram
(https://github.com/Gentleman-Programming/engram).
