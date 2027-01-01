# v3.2 automation entry points and protocols (compared with reference cli / sdk / acp / web)

This version completes the "entry points and protocols" dimension to be scriptable, resident and cross-language drivable; the model layer stays a **generic framework**:
three generic wires OpenAI-compatible / Anthropic / Gemini + a custom gateway (unified configuration,
unified credential references, unified capability probing), with no vendor-specific channel and no cloud account login.

## 1. `close ask` automation flags

| Flag | Semantics |
|---|---|
| `--json` | stdout emits newline-delimited JSON run events: `run_started`, `text_delta`, `reasoning_delta`, `tool_started`, `tool_finished`, `loop_event`, `model_retry`, `run_finished` (with answer/status/usage/session_id/turn_id/structured) |
| `--output-schema <json-or-path>` | Validates the final answer with a JSON Schema subset (type/enum/const/properties/required/additionalProperties/items/min*/max*/pattern/anyOf/oneOf/allOf/not). On validation failure it automatically does **one** repair retry with the error; on success stdout prints only the structured JSON (with `--json` it appears in `run_finished.structured`) |
| `-C, --cd <dir>` | Change the working directory (also serves as the sandbox workspace and the root for tool relative paths) |
| `--sandbox read-only\|workspace\|danger` | Per-run sandbox tier (an illegal value errors out; no silent downgrade) |
| `--permission-mode read-only\|workspace-write\|danger-full-access` | reference-compatible permission preset: maps sandbox + intercept |
| `--approval-policy ask\|never` | Overrides the approval policy (ask=smart, never=off) |
| `--profile <name>` | Select a `[[profiles]]` entry (mutually exclusive with `--provider`, validated) |
| `--session-id` | Alias of `--session`; continues the same session and persists messages/tool lines |
| `--add-dir <dir>` | Add an allowed directory for this run only (repeatable) |

Existing `--wire / --base-url / --model / --reasoning / --trace / --provider mock` are unchanged.

## 2. `close serve` resident daemon (close-app-server 1.2)

- Same TCP port: NDJSON protocol frames + HTTP `GET /healthz`, `/readyz`, `/version` (without leaking the token).
- Authentication boundary: a connection must first send `authenticate {token}`, then `hello`; the token comes from `serve.json` (0600),
  `CLOSE_SERVE_TOKEN` or `--token-file`; 3 consecutive failures drop the connection; health checks do not need a token.
- Protocol 1.2 new messages: client `authenticate` / `ping` / `create_session` / `submit_turn` /
  `list_sessions`; server `pong` / `session_created` / `session_list`.
- Persistence: `<state>/serve.db` (SQLite) stores the session cwd, turn state/queue, and the per-turn event log.
  FIFO queueing within a session; after a restart queued turns resume automatically, and turns that were running when killed get
  `error{code:"daemon_restart"}` + `turn_finished{reason:"error"}` written on recovery.
- `resume {turn_id, from_seq}` replays persisted events with seq > from_seq and subscribes to subsequent live events;
  `cancel_turn` cancels a queued or running turn; `shutdown` exits gracefully and cleans up `serve.json`.
- Approval: when smart intercept triggers, `approval_request` is sent, and the client answers once with `approval_response`.

## 3. SDK: `close sdk` + TS/Python clients

- stdio NDJSON JSON-RPC 2.0; methods: `initialize`, `session/prompt`, `session/query`,
  `session/resume`, `session/wait`, `session/working-directory/get|set`, `shutdown`.
- Notifications: `session.event`, `session.status`, `session.query.completed`, `user-question.cancelled`;
  server->client requests: `approval/request`, `user-question/ask`.
- Native slash commands: `/help`, `/status`, `/model [name]`, `/cwd [path]` (`session/query` returns
  `{kind:"command", execution:{commandId, result:{kind, text}}}`, and broadcasts `command/run|done`).
- Python SDK (pure standard library, 3.9+): `sdk/python/src/close_sdk`, tests `sdk/python/tests/test_sdk.py`.
- TypeScript SDK (ESM strict): `sdk/ts/src/{protocol,client,api,index}.ts`.

## 4. ACP: `close acp`

- Methods: `initialize`, `authenticate`, `session/new`, `session/list`, `session/resume`,
  `session/close`, `session/set_config_option`, `session/prompt`; notification `session/cancel`.
- `session/update`: `agent_message_chunk`, `agent_thought_chunk`, `tool_call`,
  `tool_call_update`; approvals go through `session/request_permission` (one-shot allow-once / reject-once).
- The session cwd is recorded in `close.db.session_meta`, for cross-process use by `session/list` / `session/resume`;
  prompts are mutually exclusive; a cancel returns `stopReason:"cancelled"`.

## 5. Web: `close web`

- Reuses the same axum backend / SQLite / runtime worker as the desktop app; arguments: `--host` (wildcards refused; must be a concrete
  local IP), `--port` (0 lets the system pick), `--no-open`, `--public-url` (display only, grants no trust),
  `--trusted-host` (repeatable), `--tls-cert/--tls-key` (rustls; must be given as a pair).
- `/api/*` and `/events` gain a Host fence: loopback is always allowed; other authorities must match
  `--trusted-host`; `/healthz`, `/readyz` are public probes; `/api/web/info` needs a Bearer token.
- A new standalone script `close-gui/web/web-standalone.js`: a browser-form status badge + `window.CloseWeb`.

## 6. Generic credential seam and provider adapters

- `close-core/src/credentials.rs`: reference syntax `env:NAME` / `keyring:<id>` / `file:<path>` /
  a bare environment variable name; `Debug` never prints the secret; supports `${VAR}` header template expansion.
- The config `api_key_ref` resolves the above references on load; `close auth set <id> --value-stdin|--value-file`
  writes the key into the credential store and prints the `keyring:<id>` reference; `close auth status [--json]` reports only
  the store type and whether the environment variable is set.
- provider: OpenAI-compatible, Anthropic and Gemini share one construction/credential/capability path; `[[gateways]]`
  declares a custom OpenAI-compatible gateway (path / auth_header / auth_prefix / api_key_env /
  headers template / models_path), referenced by a profile with `wire_api="gateway"`.
- Explicitly **not included**: any cloud account/login/OAuth, cloud sync/storage/hosting, cloud-vendor-specific adapters (such as Azure/Vertex),
  a plugin marketplace/probing that depends on cloud services, or vendor specialization; all models go through the same generic
  OpenAI-compatible / Anthropic / Gemini wire.
