# close-gui -- Local server and session layer (owns "how chat runs and how it is stored")

**Responsibilities**: start an axum local HTTP server (`127.0.0.1:<random port>`, with a per-process random API
token), stream to the frontend over SSE; run the agent worker on a **dedicated thread + dedicated tokio runtime**;
store sessions and messages in SQLite (FTS5); handle export.

> Parent guide: `../AGENT_ATLAS.md`  Frontend lives in `web/` (see `web/README.md`)

## Key files

| File | Content |
|---|---|
| `src/boot.rs` | `start_server()`: starts axum; `spawn_runtime()` starts the agent worker thread |
| `src/runtime.rs` | Worker loop: `build_tools()` / `build_providers()`, `AgentCommand` (`Cancel` / `CancelSession`) |
| `src/server.rs` | Routes and `/api/*` auth (`Authorization` token); static assets need none |
| `src/events.rs` | SSE event push (token streaming, tool calls, reasoning blocks) |
| `src/db.rs` | SQLite + FTS5 schema and migrations (including the `messages.reasoning` column) |
| `src/dto.rs` / `src/state.rs` | Request/response types, shared state |
| `src/export.rs` | Session export |
| `src/workspace.rs` | The embedded workspace's **second listener** (separate token): files / tree / terminal / tool bridge |
| `src/jobs.rs` / `src/quota.rs` / `src/logging.rs` | Background jobs, data directory budget, file logging |
| `src/failure.rs` / `src/outcome_history.rs` | A failure has exactly one exit; terminal state belongs to the transcript |
| `src/items.rs` / `src/close_ops.rs` | Close (Beta) items and local orchestration |
| `web/` | Embedded frontend (compiled into the binary; changing the frontend requires rebuilding Rust) |

For the full module list and responsibilities see `../AGENT_ATLAS.md` section 6.1.

## Things to watch (historical defects)

- If the worker thread panics inside `build_tools()` / `build_providers()` -> the worker dies ->
  every later `/api/chat` returns `500 worker_down / runtime worker unavailable`.
- The top-level agent only looks at its own `cancel_flag`; only subagents look at the process-level registry -- before changing
  cancellation semantics, read the `cancel_effective` comment in `close-core/src/agent/`.
- Frontend assets are compiled into the binary; there is no "swap the JS without rebuilding" path.

## Verify

```bash
cargo test -p close-gui
```
