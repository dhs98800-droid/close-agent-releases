# Capability coverage — what this tree actually has (5.3.x)

This page lists the **local** CLI/TUI/desktop capabilities Close Agent **5.3.x** actually ships. It is
a status table, not a benchmark: a checked capability is one that exists in code and is reachable
from the product (GUI, CLI, API or MCP/SDK surface). Entries that are narrower than the full local
surface say so in the Notes column; capabilities that do not exist are listed under **Missing / gaps** instead of
being counted as done.

Status legend: **Implemented** = reachable end-to-end; **Partial** = mechanism exists but the
expected surface or entry point is missing; **Missing** = no implementation. Evidence paths
are relative to the repository root.

| # | Local capability | Status | Our evidence (5.3.x) | Notes / gap |
|---|---|---|---|---|
| 1 | Interactive terminal UI | Implemented | `close-cli/src/tui/` (ratatui + crossterm): sessions, composer, panes, approvals, ask mode, automation panel, help overlay, 33 slash commands with Tab completion/help/error suggestions | 33 commands include `/provider`, `/plan`, `/search`, `/compact`, `/changes`, `/automation`, `/steer`, `/inject`, `/followup`, `/jobs`, `/export`, `/workspace`, `/mcp`, `/usage`, `/doctor`; not remappable |
| 2 | Non-interactive exec | Implemented | `close ask` (`close-cli/src/main.rs`): one-shot turn with `--steps --provider/--profile --trace --wire --base-url --model --reasoning --session/--session-id` plus automation flags `--json --output-schema -C/--cd --sandbox --permission-mode --approval-policy --add-dir`; tests `close-cli/tests/v320_ask_automation.rs` | A one-shot `close ask` process exits after its turn, so `bg_*` jobs do not survive across processes |
| 3 | Session/thread persistence + resume | Implemented | SQLite sessions/messages/events (`close-gui/src/db.rs`, `close-gui/src/session_log.rs`), `close session list/show/new/rename/pin/delete/truncate/fork/revert/archive/unarchive/search/log/telemetry/replay/recover/deliverables`, `close ask --session`, TUI `/sessions`/`/load`; `close serve` persists a turn queue in `serve.db` | GUI-hosted in-memory turn ring does not survive an app restart (resume after restart uses the SQLite history; `close serve` is the durable daemon path) |
| 4 | Fork a conversation | Implemented | `close session fork` / `revert` (revert keeps a backup fork), API fork, session event log fork | — |
| 5 | Archive instead of delete | Implemented | `sessions.archived`, `close session archive/unarchive`, GUI sidebar archive | — |
| 6 | Full-text history search | Implemented | FTS5 `message_fts` (trigram) over conversation titles + message content in `close-gui/src/db.rs::search_all`; GUI sidebar search panel (`GET /api/sessions/search`, grouped title/content snippets, highlights, click-to-jump) and `close session search [--json]` / `close session show <id> --at <message_id>` share the envelope; archive/time/paging filters, safe LIKE fallback for short or syntax-heavy queries, auto-rebuild of missing/legacy index | GUI exposes archive filter + paging; time range filters are API/CLI only |
| 7 | Shell/exec tool | Implemented | `run_shell` (`close-core/src/tools/run_shell.rs`), journaled workspace pre-image, screened command policy; 4.0 adds `terminal_open/send/read/signal/close/list` persistent terminals and `run_code` | PTY path in `unified_exec` is limited to platform-native + Unix builds; `run_code` uses a fresh JS context per call |
| 8 | Approval policy | Implemented | Sandbox tiers `read-only/workspace/danger` + approval tiers `auto/smart/block/off` + risk judge + permission allow/deny prefix rules + approval cards in GUI/TUI/CLI; 4.0 adds permission presets (`close permission`), per-session `ask`/`never` approval policy with `approval/asked`+`approval/decided` audit events, sandbox escalation, project-trust matrix and the Safety settings panel (`close-core/src/permissions.rs`, `project_trust.rs`, `sandbox_policy.rs`, `close-gui/web/permission-panel.js`) | Permission rule edits still take effect after restart; trust matrix is local per project (no org policy distribution) |
| 9 | OS-level sandbox | Implemented | Kernel confinement in the DEFAULT build on macOS (Seatbelt), Linux (bwrap → Landlock) and Windows (ACL restricted token runner); probe-ordered fail-closed provider (`sandbox_provider.rs`), per-call policy + session grants (`sandbox_policy.rs`), permission presets + per-session ask/never approval + audit events (`permissions.rs`), project trust matrix (`project_trust.rs`), SSH sandbox (`sandbox_ssh.rs`); CLI `sandbox show|check|ssh`, `permission`, `trust`; GUI `/api/sandbox/status` + Settings panel | Windows ACL and Landlock ABI 1–2 report `partial` enforcement; a host with no usable backend reports `policy-only` and fails confined calls closed; network policy is a separate layer |
| 10 | `apply_patch` patch format | Implemented | Freeform `*** Begin Patch` tool (`close-core/src/tools/apply_patch.rs`): multi-file, multi-hunk, atomic, path-safe, Move-to conflict detection (3.1.0) | Independent implementation |
| 11 | MCP client + server | Partial | `close-mcp/`: stdio/SSE/streamable config in `~/.close-code/mcp.json`, tools as `mcp__<server>__<tool>`; full local management `close mcp serve|list|add|remove|enable|disable|probe|tool|resources`; GUI local MCP drawer (`mcp-panel.js`) with per-tool toggles and resources; `close mcp serve --stdio` and bundled `close-mcp` expose our tools | No remote MCP OAuth/account login (local-first by design); servers are configured locally |
| 12 | AGENTS.md / project instructions | Implemented | `project_instruction_reminder` (`close-core/src/agent.rs`) injected into the prompt | — |
| 13 | Config profiles / model providers | Implemented | `config.rs` profiles + `[[gateways]]` + user `[[vendors]]` presets + registry; generic OpenAI-compatible / Anthropic / Gemini wires; 8 local vendors (Ollama, LM Studio, llama.cpp, vLLM, SGLang, LocalAI, MLX, Jan) + discovery; profile `api_key_env` / `headers` and credential references (`credentials.rs`); `close models`, `close providers`, `close auth` | One generic provider path for every vendor; no provider-exclusive channel or default binding |
| 14 | Context compaction | Implemented | 70/85/95 watermarks + reduction ladder + summaries + compaction engine (threshold policy, tool-result pruner, overflow retry cap, checkpoints in `compaction_engine.rs`); tools `context_budget`, `context_checkpoint`, `new_context_window`; GUI compaction rows / context pressure strip; TUI `/compact`; `palette.action.compact` | No `/recap` command; checkpoint/new-window are model-called tools |
| 15 | Usage / token accounting | Implemented | `usage_events`, `/api/usage`, GUI Usage pane, `close usage --days N [--json]`; replay-aware token meter (`token_meter.rs`) | Local estimates used when a provider reports no usage |
| 16 | Result review by a second model | Implemented | `advisor.rs` + `consult_advisor` + GUI advisor chip; advisor must differ from worker; `advisor_skipped` events carry the real reason | No standalone `close review` command for diffs/commits yet |
| 17 | Image/vision input | Implemented | Vision content in providers + attachments; `generate_image` tool + independent Settings → Image generation endpoint | Endpoint/model/key are user-configured; no bundled image provider |
| 18 | Skills | Implemented (extra) | `SKILL.md` packs under user/project roots, `close skill list/show/validate`, `use_skill` loads on demand (`docs/SKILLS.md`) | Local packs only |
| 19 | Plugins / WASM | Implemented (extra) | `close-plugins/` signed WASM host + manifest plugin directories (skills+MCP+hooks) + local market index with hash checks (`close-plugins/src/market.rs`); `close plugin add|install|list|remove|info|keygen|sign|search|detail|update|enable|disable|source|status`; Settings → Services / extensions panel | Local install and local `index.json` market only; no remote registry fetch |
| 20 | LSP symbols/references | Implemented (extra) | `close-lsp/`; `find_symbol`/`find_references` LSP-first with text fallback (`CLOSE_LSP=0` forces fallback) | Client-side lookup only, not an IDE extension |
| 21 | Background jobs + shared CLI/TUI/GUI tool surface | Implemented (extra) | `bg_jobs` table + `close-gui/src/jobs.rs`; shared registration in `close-gui/src/tool_surface.rs` — GUI, `close tools`, `close ask` and the TUI all see 86 model-visible tools in the GUI shared registry (the CLI surface hides the GUI-only visualization/drawing/panel tools unless `[tools] cli_gui_tools = "show"`) = 91 registered built-ins (68 built-in model-facing + capability-gated read_media) + 18 host-surface tools (`HOST_SURFACE_TOOLS`: `recall`, `memory_*`, `fork_agent`, `delegate_external_agent`, `bg_*`, Close orchestration, `lsp_bridge`/`mcp_bridge`); TUI `/jobs` lists/stops them; `job_list/job_output/job_kill` tools and the `close serve` turn queue | A one-shot `close ask` process exits after its turn, so background jobs do not survive across processes; GUI/TUI are long-lived |
| 22 | Self-update | Implemented (extra) | `update.rs` whole-directory swap + rollback, signed `latest.json`, `close update check/install/sign` | Distribution trust remains ad-hoc/self-signed; see INSTALL |
| 23 | Command palette + help/shortcuts overlay (extra) | Implemented (extra) | `close-gui/web/command-palette.js`: `Ctrl+K` palette (filter in English or Chinese, run actions), `?` help overlay rendering shortcuts from the live binding table with version/path metadata and diagnostic entries; session-log entry uses the i18n dictionary | GUI only; the TUI keeps `?` help and 33 slash commands |
| 24 | Scheduled automation, goals, team tasks, workflows, webhooks | Implemented (extra) | 13 automation tools (`schedule_*`, `get_goal`/`create_goal`/`update_goal`, `team_task_*`, `workflow`, `ralph`); CLI `close schedule|goal|team|workflow|webhook`; TUI `/automation`; GUI Automation panel (`automation.js`) | Time zones are fixed offsets + common IANA offset table (no full tzdata/DST); RRULE is a bounded subset (SECONDLY/BYSECOND/BYYEARDAY/BYWEEKNO rejected); `workflow` is a declarative JSON DAG (agent/tool/shell/script/map); script steps run bounded in-process JS over JSON data (no fs/net/process bindings), without an external Node process runtime; webhook rule secrets are plaintext in local JSON and delivery is at-least-once |
| 25 | Long-term memory | Implemented (extra) | `memory_write`/`memory_search`/`memory_list`/`memory_delete` on the shared tool surface (`close-core/src/memory_tools.rs`); CLI `close memory list|add|search|remove`; GUI Settings → Memory (`memory-panel.js`, `/api/memory*`); project-memory digest in the system prompt; local JSON store at `<data>/memory/index.json` (`docs/MEMORY.md`) | Local lexical store with per-scope capacity eviction; no embedding/vector service or cloud sync |
| 26 | Local daemon + attach | Implemented (extra) | `close serve` (`close-cli/src/serve_cmd.rs`, `close-cli/src/main.rs`, protocol 1.2 in `close-app-server/src/protocol.rs`): TCP NDJSON, `authenticate` then `hello`, `ping`, `create_session`, `submit_turn`, `list_sessions`, `resume`; `GET /healthz`, `/readyz`, `/version`; durable `serve.db` queue/event log; `close attach` talks to a running app; tests `close-cli/tests/v320_serve_daemon.rs` | TCP only (no Unix socket); approval waits do not survive restart; event log has no ring eviction |
| 27 | SDK / ACP / Web entry points | Implemented (extra) | `close sdk` stdio NDJSON JSON-RPC 2.0 with TS and pure-stdlib Python clients (`sdk/ts`, `sdk/python`, `close-cli/src/sdk_server.rs`); `close acp` ACP agent (`acp_server.rs`); `close web` with Host fence, trusted hosts and TLS (`web_cmd.rs`); tests `v320_sdk_protocol.rs`, `v320_acp_protocol.rs`, `v320_web_cli.rs` | ACP lacks per-session MCP mount and image/audio prompts; TS SDK was not runtime typechecked/tested on this machine (no Node/npm); `close web` has no PWA manifest/service worker and TLS automation is manual smoke only |
| 28 | Session event log / telemetry / replay / recover | Implemented (extra) | Append-only `session_events` + materialized projection + checkpoints + v0→v4 migration + interrupted-turn recovery (`close-gui/src/session_log.rs`); CLI `close session log|telemetry|replay|recover`; GUI session-log drawer (`session-log.js`) now fully i18n-keyed | Projection repair is explicit (`replay`); GUI-hosted event ring is process-local |
| 29 | Typed deliverables and office documents | Implemented (extra) | `present` tool + deliverables persistence + SSE + `close session deliverables`; `document_read/create/convert/render/recalculate` tools (`close-core/src/document.rs`, `document_kit.rs`, `office.rs`); CLI `close office convert|render|recalculate`; GUI deliverables panel | External LibreOffice/poppler renderers were not installed on the build machine, so only the typed `OFFICE_UNAVAILABLE` path is verified; built-in preview is HTML/text with an ASCII preview font (CJK placeholder glyphs) |
| 30 | Services, layered profiles and config HMR | Implemented (extra) | Service registry + reversible effects + plugin lifecycle, layered bundle/patch profiles and config hot reload (`close-core/src/services.rs`, `close-gui/src/eco_api.rs`); `close services` (+ hidden `close profile`); GUI Settings → Services (`services-panel.js`, `/api/services`, `/api/profile/reload`) | HMR watches the explicitly configured file set; plugin install remains local |
| 31 | Permission presets and project trust | Implemented (extra) | `close-core/src/permissions.rs` (read-only / workspace-write / danger-full-access + derived custom, per-session ask/never, audit events), `project_trust.rs`; CLI `close permission show|catalog|use`, `close trust list|show|set|clear`; GUI Safety panel (`permission-panel.js`) | Local per-project trust; no remote policy distribution |
| 32 | External sub-agents and hook dialects | Implemented (extra) | `fork_agent` + `delegate_external_agent` (stream-json / app-server / acp / agent-sdk adapters in `close-core/src/external_agent.rs`, `ecosystem.rs`); `close subagents`; settings-json / hooks-json compatible hooks parsed by `hooks_compat.rs`; `close hooks list` | Requires the matching CLI installed on this machine; protocol paths are verified with mock binaries, not every real third-party CLI version; compatibility parsers are independent implementations, no third-party source copied |

**Scorecard (project-local, not a benchmark).** Core rows 1–17: 16 Implemented + 1 Partial
(row 11, remote MCP OAuth login) = 16.5 / 17 ≈ 97%. Including extras 18–32: 31 Implemented + 1
Partial = 31.5 / 32 ≈ 98%. The count is derived from the statuses above; a Partial is worth 0.5
and does not claim parity of shape or UX. Rows 18–32 are extra Close Agent capabilities counted
separately so the core score is not inflated by extras.

## Missing / gaps (tracked for the next releases)

These are **not** implemented in 5.3.x and must not be described as available.
They stay visible as tracked roadmap items; where marked **good first issue**
they are scoped for new contributors.

> **2026-12-17 4.0.2 todo-zero review**: the items below are classified one by one; there is no leftover source-level TODO/FIXME or unfinished placeholder:
> - Explicitly not done for local-first reasons: cloud account/login/OAuth, cloud marketplace, remote MCP OAuth.
> - Platform/external dependencies: IDE extension, notarization (needs a developer certificate), system notifications/tray (needs native integration).
> - Feature increments left for later versions: a standalone `close review`/user worktree CLI, voice input, init AGENTS.md,
>   support bundle (needs redaction/archiving design), computer use, Close Phase 2.
> - 4.0.2 has completed `close doctor` and `close completions`; see `docs/CLI-LAUNCH-PLAN.md` §12 and
>   `docs/CLI-STYLE.md` §13.

- **No IDE extension** (G02): VS Code / JetBrains IDE integrations are absent; only LSP symbol lookup exists. — **roadmap** · **good first issue**: a thin LSP-backed editor client.
- **No remote extension marketplace / store** (G03): skills/plugins/MCP are configured locally;
  plugins may install from a local `index.json` index, but there is no remote registry fetch,
  cloud account, or remote install cards. — **roadmap**: community-run local plugin index tooling.
- **No remote/cloud tasks, cloud accounts or OAuth cloud login** (local-first by design): model
  calls go only to the endpoint or gateway the user configures; there is no hosted service,
  sync, telemetry upload, or provider-exclusive channel.
- **MCP remote OAuth/login**: server configuration is local JSON only; no account login flow.
- **`close review` + user worktree management** (G11): **retained**: review/diff data and
  rollback are already exposed by `close changes` / `close undo` and the GUI diff panels, and
  internal sub-agent worktree isolation exists; a standalone review command and user-facing
  worktree CLI are a feature addition, not an unfinished placeholder, so they stay out of
  4.0.2's todo-zero scope.
- **System notifications / tray badges** (G12): sounds and in-app chips only.
- **Visual/brand/theme/IA polish** (G13): light / dark / follow-system themes are implemented; two workflows (Chat and Close Beta)
  still sit side by side. UI copy is keyed through the i18n catalogue with en/zh complete and
  seven overlay locales at ≥16% coverage with English fallback; hardcoded CJK outside the
  catalogue is rejected by `v313_copy_i18n.rs`.
- **Computer use / logged-in browser reuse** (G18): embedded workspace browser tools only.
- **Notarization / release signing** (G19): macOS ad-hoc, Windows self-signed; see
  [v3/INSTALL.md](./v3/INSTALL.md). — **roadmap** · **good first issue**: notarized macOS builds and a real Windows code-signing certificate.
- **Voice input** (G20), **migration import / init AGENTS.md** (G21), **support bundle**
  (G22): retained for a later release (no bundled local speech engine; AGENTS.md bootstrap is a
  template flow, not a missing implementation). **`close doctor` (G22) is now implemented (4.0.2)**:
  `close doctor [--json]` reports CLI/app versions, bundle resolution, the `close` launcher,
  PATH, `.zprofile` block and `launcher.json`, each with a next step (`close-cli/src/doctor.rs`).
  Shell completion scripts are also available via `close completions bash|zsh|fish`.
- **Close mode is Beta**: dispatch requires the running GUI; no automatic decomposition. — **roadmap**: Close mode Phase 2.
- **Residual limits of implemented rows** are listed in the Notes column and repeated in
  the dated release records: automation timezone/RRULE subset,
  declarative workflow DAG, plaintext webhook rule secrets, external sub-agent CLI availability
  and mock-only protocol verification, ACP per-session MCP/image/audio gaps, untested TS SDK,
  TCP-only serve with non-persistent approval waits, web PWA/TLS gaps, uninstalled external
  document renderers, and fresh-context `run_code`. — **roadmap** · **good first issue**: OS keychain storage for webhook rule secrets; Landlock ABI 3+ and Windows ACL `full` enforcement.
- **One-shot `close ask`** cannot keep `bg_*` jobs alive after the turn ends; use the GUI/TUI
  or `close serve`.
- **Linux / Windows-ARM targets remain `verified = false`**: `linux-x86_64`, `linux-aarch64` and `windows-aarch64` are `verified = false` in `build/targets.toml`; Linux x86_64 and aarch64 packages were built for 5.3.1 but the targets are not declared verified, and building these targets from source needs `--allow-unverified` — **roadmap** · **good first issue**: complete real end-to-end builds and smoke tests, then mark the targets verified.

## What this does NOT claim

- A weighted percentage is a project scorecard, not a benchmark: it says the local capability
  exists, not a comparative UX benchmark.
- Capabilities that are explicitly absent: an IDE integration, a remote plugin marketplace,
  remote/cloud tasks, voice, notarized distribution, and worktrees as a user-facing workflow.
- The desktop UI is a Tauri WebView with a light theme; the TUI is a functional ratatui shell,
  not a pixel clone.
- No third-party product source, comments, license or NOTICE files were copied. The
  settings-json / hooks-json hook parsers and the external `app-server` / `stream-json` sub-agent
  protocol adapters are independent implementations kept only for generic interoperation.

## Portability status (5.3.x)

- `winreg` removed; GPU detection uses cross-platform `sysinfo`.
- `libc` is a normal cross-platform dependency of `close-core` (workspace dependency, no
  platform-exclusive crate); every `libc::` / `std::os::*` use sits behind a `cfg(unix)` /
  `cfg(target_os)` branch, and `scripts/platform-audit.py` reports 0 unguarded hits.
- The kernel sandbox backends are compiled per target in the default build (macOS Seatbelt,
  Linux bwrap→Landlock, Windows ACL runner); `platform-native` remains only as the opt-in PTY
  feature in `unified_exec`.
- `scripts/platform-audit.py` must report 0 unguarded platform APIs; cross-compilation depends
  on the host toolchain documented in [../BUILD.md](../BUILD.md).

## How to verify a row

```bash
close tools                 # GUI registry: 86 model-visible = 68 built-in + 18 host-surface; CLI hides GUI-only tools (override cli_gui_tools); 91 built-ins registered; + MCP/plugins
close --help                # every CLI subcommand
close session search --help # full-text search over titles and message content
close models list           # profiles / active model
close providers             # configured + detected local providers
close mcp list              # configured MCP servers and their tools
close sandbox show          # active tier, capability (kernel), runner, enforcement, trust/preset
close permission catalog    # permission preset catalog
close trust list            # project trust matrix
python3 scripts/doc-claims.py
```
