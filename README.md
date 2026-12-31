# Close Agent

> Copyright (c) 2026 NullVektor. Dual-licensed under Apache-2.0 OR MIT.

Close Agent is a local-first AI agent workbench for macOS, Windows and Linux (Linux is a declared target; see [docs/PLATFORM-PORTS.md](./docs/PLATFORM-PORTS.md)): a Tauri desktop GUI, a terminal TUI and a `close` CLI that share one conversation store, one tool registry and one change journal. It runs against any chat-completions, native-messages or inline-data compatible endpoint — local or self-hosted — and keeps sessions, file backups and undo history on your machine.

Every file write goes through a journal you can revert, every tool call is recorded, and a run can be replayed and checked — so "what did the agent actually do" has an answer that does not depend on the model's own summary. Updates arrive as an Ed25519-signed manifest whose hashes you can verify yourself; the installers are dual-licensed (MIT OR Apache-2.0) and the source tree ships with every release.

> **Version scope**: this page describes the **5.3.x** series. The exact version of a build is whatever `close --version` reports. Dated release records live in the `CHANGELOG-*.md` files and are historical documents; they are not rewritten when capabilities change.

## Install and first launch

### macOS
1. Open `Close-Agent-<ver>-macOS-arm64.dmg` and drag **Close Agent** into `/Applications`.
2. The build is ad-hoc signed and not notarized, so Gatekeeper may block the first open. Use **System Settings → Privacy & Security → Open Anyway**, or run:
   ```bash
   xattr -dr com.apple.quarantine "/Applications/Close Agent.app"
   ```
3. On first access to the OS keychain, allow the access prompt. Reinstalling changes the signature, so macOS asks again — that is expected with ad-hoc signing; it is not a failure.

### Windows
1. Run `Close-Agent-<ver>-Setup.exe`.
2. Public builds are Authenticode-signed with a self-signed certificate, so SmartScreen may warn on other machines; choose **More info → Run anyway**.
3. Launch **Close Agent** from the Start Menu.

### From source
Read [BUILD.md](./BUILD.md) first: it lists the runtime payloads you must provide in `build/runtime-manifest.toml`.

```bash
# macOS / Linux
bash build.sh --check
bash build.sh
```

```powershell
# Windows
.\build.ps1 -Check
.\build.ps1
```

Requires Rust stable and Tauri CLI 2 (`cargo install tauri-cli --version "^2"`).

## First run

1. Open the desktop app with `close app` (or from your launcher). Bare `close` in a terminal opens the TUI.
2. Open **Settings → Models**. Add a model profile with base URL, API key and model id, or run `close models discover` / `close models add` to configure one from the CLI. Local servers are detected with `close providers` (Ollama, LM Studio, llama.cpp, vLLM, SGLang, LocalAI, MLX, Jan).
3. Choose a workspace directory in **Settings → General**. Tool file writes default to this root.
4. Type a task and press **Ctrl+Enter** to send (**Enter** inserts a newline). Use the **Plan / Do** switch left of the input: Plan hides side-effecting tools (read-only analysis); Do executes.
5. On first run a three-step wizard starts from the safe default (**balanced** autonomy + **workspace** sandbox): probe local runtimes, or enter a custom endpoint and run **Test connection**, then pick the workspace. You can skip it and configure models later; existing config in `~/.close-code/config.toml` is picked up automatically.

## What works in 5.3.x

### Sessions, folders and history
- Sidebar with folders, categories, pinning, rename, delete, archive/unarchive, multi-select delete and lazy paging.
- `close session list|show|new|rename|pin|unpin|delete|truncate|fork|revert|archive|unarchive|search`.
- `close export --session <id> --format json|md` exports a conversation; `close ask --session <id> "..."` continues it.
- **GUI export**: the command palette and each session row menu export the current conversation as JSON or Markdown through `GET /api/sessions/{id}/export?format=json|md`, sharing the CLI export implementation.
- **Search**: the GUI sidebar search box and `close session search` match both conversation titles and message bodies via SQLite FTS5 (`message_fts`, trigram). Results show grouped snippets, highlights and a target `message_id`; clicking a hit jumps to the message. `close session show <id> --at <message_id>` opens the matching window; short or FTS-syntax-heavy queries fall back to literal LIKE safely, and a missing/legacy index is rebuilt or reported as degraded.

### Agent loop, context and evidence
- Evented turn loop over chat-completions, native-messages and inline-data wires, with native thinking dialects detected per endpoint/model and intensity tiers restricted to what the endpoint accepts.
- Context governance: 70/85/95 usage watermarks, a reduction ladder, `context_budget`, `context_checkpoint`, `new_context_window`, and task checklists via `todo_write` whose completion requires evidence in the plan ledger.
- Turn outcomes (`done`, `needs_input`, `blocked`, `cancelled`, `failed`) carry the files, commands and notes the harness observed, plus a next-step hint on failure. A turn wall-clock cap (default 30 minutes) is configurable in **Settings → Safety**.
- Cancel/steer and Stop are available in GUI, TUI and CLI; `close undo` reverts file changes.

### Tools
`close tools` lists the shared registry the agent can call: **79 model-visible tools** in the GUI = **61 model-facing built-in tools** + **18 host-surface tools** (`HOST_SURFACE_TOOLS`: `recall`, `memory_write`/`memory_search`/`memory_list`/`memory_delete`, `fork_agent`/`delegate_external_agent`, Close orchestration `close_plan`/`close_dispatch`/`close_status`/`close_stop`, `bg_start`/`bg_read`/`bg_append`/`bg_stop`/`bg_list`, `lsp_bridge`, `mcp_bridge`). In CLI runs the GUI-only visualization/drawing/panel tools (`present`, `generate_image`, `workspace_open`/`workspace_act`/`workspace_read`, `show_image`, `screenshot`) are hidden from the model (override with `[tools] cli_gui_tools = "show"`). **84 built-in names are registered**: 61 exposed, 23 hidden — 4 legacy aliases are re-routed to their exposed replacement and 19 retired implementations stay callable for old transcripts (read_media is capability-gated and injected only when the model declares video/audio input). Configured MCP/plugin tools join the shared registry dynamically. Run `close tools --all` or call `tool_help` for full schemas. Built-in families:

| Family | Tools |
|---|---|
| Files & patching | `read_file`, `write_file`, `delete_file`, `apply_patch` (freeform `*** Begin Patch`, multi-file, atomic, path-safe) |
| Search & code intel | `grep_files`, `list_dir`, `find_symbol`, `find_references` (LSP-first when a server is available, text fallback) |
| Execution | `run_shell` (screened command policy, journaled workspace pre-image) |
| Web & workspace | `web_search`, `fetch_page`, `workspace_open`, `workspace_read`, `workspace_act`, `generate_image` |
| Agent control | `spawn_agent`, `ask_user`, `todo_write`, `consult_advisor`, `view_task`, `use_skill`, `tool_help`, `context_budget`, `context_checkpoint`, `new_context_window` |
| Automation | `schedule_create`, `schedule_list`, `schedule_view`, `schedule_edit`, `get_goal`, `create_goal`, `update_goal`, `team_task_create`, `team_task_list`, `team_task_get`, `team_task_update`, `workflow`, `ralph` |
| Terminal | `terminal_open`, `terminal_send`, `terminal_read`, `terminal_signal`, `terminal_close`, `terminal_list` |
| Program | `run_code` (in-process JavaScript context per call) |
| Deliverable | `present` (typed deliverables persisted and streamed to the GUI/CLI) |
| Documents | `document_read`, `document_create`, `document_convert`, `document_render`, `document_recalculate` |
| Sessions | `session_search`, `session_event_search`, `session_trace`, `session_event_trace`, `session_event_read`, `list_session`, `list_workspace` |
| Jobs | `job_list`, `job_output`, `job_kill` |

The same registration path (`close-gui/src/tool_surface.rs`) is shared by the GUI, `close ask`, `close tools` and the TUI, so all of them see the orchestration tools (`close_plan`, `close_dispatch`, `close_status`, `close_stop`), `recall`, long-term memory tools, `fork_agent` / `delegate_external_agent`, background job tools (`bg_start`, `bg_read`, `bg_append`, `bg_stop`, `bg_list`), bridge tools and configured MCP/plugin tools.

### Changes, undo and deliverables
- Every mutating tool is journaled with a pre-image before the write. `close changes` lists recent turns; `close undo [TASK] [--path P] [--json]` reverts; `close redo` is available in the TUI.
- Deletes move to `close_trash/` under the data root, never a hard delete.
- Deliverables — files created/modified/trashed by a conversation — are listed in the GUI deliverables panel and derived from the journal/manifest.
- Backups that cannot be protected (above size caps or excluded binaries) are reported explicitly in the tool output and change metadata, not silently presented as undoable.

### Plans, advisor and Atelier
- `todo_write` + the plan ledger gate checklist completion on observed edits/commands/read-back evidence. The GUI shows a plan strip and Plan mode is read-only.
- An optional **advisor** (second model) reviews plans and risky choices; it must differ from the worker model, and a skipped review is rendered as `advisor_skipped` with the actual reason.
- **Atelier** is the formal local autonomy and orchestration mode: Frame → Forge → Prove → Land → Distill with frozen contract cards, executable acceptance checks, an append-only hash-chained ledger, a durable mission view and witness-driven repair. CLI: `close super "<goal>"` and `close mission list|show|read|events|promotions|pause|resume|stop`; GUI: the **Atelier** sidebar entry opens the mission workspace (missions, budget bars, contract/witness cards, receipts). The legacy Close conversation mode is disabled in the GUI (no Close tab, entry or task rail); `close close` and `close item` remain only as compatibility CLI shims.

### Workspace right panel
Six tabs: **Browser**, **Files**, **Canvas**, **Side chat**, **Terminal · Review**, **Sub-agents**. `workspace_open/read/act` drive the embedded browser; the review tab shows this turn's created/modified/deleted files with per-file diffs.

### Models, usage and configuration
- Profiles live in `~/.close-code/config.toml` (`[[profiles]]`), with optional user-defined `[[vendors]]` presets and `thinking_wire` / `wire_api` controls. `close models list|discover|add|use|remove`; `close settings show|set`.
- Reasoning (off/on/auto) and effort tiers are per-dialect; unsupported tiers are not offered.
- API keys can be held in the OS keychain (Settings → Safety; explicit read/migrate/retry actions) or kept in plaintext in `config.toml`. Failed keychain reads are listed per model with retry/refill actions.
- Usage ledger: **Settings → Usage** and `close usage --days 30 [--json]`.

### Safety and approvals
- Sandbox modes: `read-only`, `workspace` (default) and `danger`; enforced by an in-process capability policy for writes, child programs, shell strings and environment (`close sandbox show|check`).
- Approval tier: `auto` (follow sandbox), `smart` (ask in the conversation), `block` (refuse), `off`. In smart mode a rule table decides known cases and an optional risk judge model handles undecided calls; judge timeout falls back to the deterministic table. Approval cards wait up to `approval_timeout_secs` (default 600 s) and then return an explicit timeout instead of hanging.
- Permission allow/deny prefix rules, a permanent safety allowlist (`close allowlist list|add|remove`), outbound network modes `off` / `log` (default) / `strict` with an allowlist, and absolute protection for Close Agent's own data directories.

### Self-Evolving Tools
`self_evolve` can author and persist new tools at runtime under `~/.close-code/tools/`; they survive GUI/CLI restarts and load into the same registry as built-ins. It is one of the 84 registered built-ins outside the 61-tool built-in model-facing surface.

### MCP, skills, plugins and LSP
- **MCP client**: declare servers in `~/.close-code/mcp.json` (conventional `mcpServers`; stdio `command`/`args` or SSE/streamable `url`). Tools appear as `mcp__<server>__<tool>`; `close mcp list` reports status and a failing server is skipped, never fatal. Servers are configured locally in that file; `close mcp serve|list` are the available commands.
- **MCP server**: `close mcp serve --stdio` (or the bundled `close-mcp`) exposes Close Agent's tools to another MCP client.
- **Skills**: `SKILL.md` packs under `~/.close-code/skills/<name>/` or `<workspace>/.close/skills/<name>/`; `close skill list|show|validate|match`, `use_skill` loads the body on demand. v4.1.0 adds smart routing: the system prompt carries an explicit "load with use_skill" catalog, English/Chinese triggers/tags (optional frontmatter) score each request, and a matching turn gets a `use_skill` hint (or auto-loaded body) via `[skills]` in config.toml (`mode = "hint" | "auto" | "off"`, `threshold`, `max_matches`, `remind_on_skip`). See [docs/SKILLS.md](./docs/SKILLS.md).
- **Plugins**: signed WASM plugins and manifest directories (skills + MCP + hooks) via `close plugin add|install|list|remove|info|keygen|sign`. Installation is local from files on this machine; nothing is fetched from a remote registry.
- **LSP**: `find_symbol` / `find_references` query rust-analyzer / gopls / clangd / typescript-language-server / pyright when detected and fall back to text search (`CLOSE_LSP=0` forces fallback).

### Shared tool surface
`close tools` prints the complete shared registry the agent can call:
**79 model-visible tools** (GUI) — the 61 built-in model-facing tools plus 18
host-surface tools (`recall`, `memory_*`, `fork_agent`/`delegate_external_agent`,
Close orchestration, `bg_*`, bridge tools) — together with any configured
MCP/WASM plugin tools. It is the same registration path the desktop app,
`close ask` and the TUI use. `close tools --all` shows the full description of
each.

The live embedded manual (also returned by `tool_help`) documents every tool's
parameters, behavior and pitfalls, including the complete table of the 84
registered built-in names (61 built-in model-facing; 18 host-surface tools; 79
total model-visible in the shared registry; 4 legacy aliases + 19 retired
implementations remain callable).

### Automation, long-term memory and services
- **Scheduled automation**: 13 model-visible tools (`schedule_*`, `get_goal`/`create_goal`/`update_goal`, `team_task_*`, `workflow`, `ralph`), CLI `close automation [schedules|goals|team|workflows|webhooks] [--json]` and `close schedule|goal|team|workflow|webhook`, TUI `/automation`, and the GUI Automation panel. Schedules store durable rules in the local data root; goals persist across turns; team tasks are a shared board; workflows are declarative JSON DAGs. Residual limits are listed under **Known limitations**.
- **Long-term memory**: `memory_write`, `memory_search`, `memory_list`, `memory_delete` on the shared tool surface; CLI `close memory add|list|search|remove`; GUI **Settings → Memory**; a project-memory digest is injected into the system prompt. The store is local JSON at `<data>/memory/index.json` (see [docs/MEMORY.md](./docs/MEMORY.md)).
- **Services and profiles**: `close services`, `close profile` (hidden CLI alias), layered bundle/patch profiles and config HMR, surfaced in **Settings → Services**.
- **Permission presets and project trust**: `close permission show|catalog|use`, `close trust list|show|set|clear`, and the Safety settings panel.
- **Apps and protocols**: `close serve` (local TCP daemon, close-app-server protocol 1.2 with `serve.db` queue), `close sdk` (stdio JSON-RPC + TS/Python SDK), `close acp`, `close web` (loopback/trusted-host web UI), `close auth status|set` (local credential references), `close office convert|render|recalculate`, and hidden maintenance entries `close hooks|im|subagents`.
- **Session event log**: append-only `session_events` with checkpoints, telemetry, replay, recovery and fork; CLI `close session log|telemetry|replay|recover|deliverables`; GUI session-log drawer.
- **Deliverables and documents**: `present`, `document_*` tools, deliverables SSE + `close session deliverables`, and the office CLI; see [docs/CHANGELOG-4.0.0.md](./docs/CHANGELOG-4.0.0.md).

### Updates
`close update check|install|sign` with an Ed25519-signed `latest.json` manifest (manifest signature plus sha256/size checked; the installers themselves are ad-hoc/self-signed), whole-directory swap and automatic rollback. The authoritative release repository is `dhs98800-droid/close-agent-releases` (`close settings set update-source dhs98800-droid/close-agent-releases`, or configure an https `latest.json` URL) and the trusted signing public key lives in **Settings → General**. Unsigned or invalid manifests are refused. The macOS build produces the updater's `app-bundle-zip` next to the `.dmg`; Linux and Windows ship standalone `close` CLI executables as `executable` update units (`scripts/build-cross-cli.sh`), per `docs/release-format.toml` `[update_assets]`. The manual installers (DMG, NSIS `.exe`) are never update units; which update units a given release actually produced is listed in that release's notes and in its `latest.json`.

## What "sandbox" means in this build

Every mutating tool goes through ONE policy layer (`close-core/src/sandbox/` + `sandbox_provider.rs`): a tier (`read-only` / `workspace` / `danger`), per-call workspace boundary + explicit extra writable roots, a child-program allowlist, a screened shell string, a scrubbed environment, journal pre-imaging, and **kernel confinement for every child process in the DEFAULT build on all three desktop platforms**: macOS **Seatbelt** (`sandbox-exec` with a validated, self-checked SBPL profile), Linux **bwrap → Landlock** (functional probes in preference order; Landlock applies its ruleset in `pre_exec` with ABI 1–2 reported as `partial`, ABI ≥3 `full`), and Windows **ACL restricted token** (`WRITE_RESTRICTED` token + capability SIDs through the `close-sandbox-runner` helper). No platform backend hides behind a default-off feature: platform differences are `cfg(target_os)` branches plus runtime probes, and the tree still compiles everywhere. `sandbox::capability()` reports `kernel` only when the host probe succeeds; `close sandbox show`, `GET /api/sandbox/status` and Settings report the selected runner and enforcement (`full` / `partial`). When no backend is usable a confined tool call fails closed (`SANDBOX_UNAVAILABLE`) instead of running unconfined; `danger` stays the explicit opt-out. Per-call policy (session override > deployment default, live writable-root grants), one-shot approval escalation (`sandbox_permissions` + `justification`), permission presets (`read-only` / `workspace-write` / `danger-full-access` + derived `custom`), per-session `ask` / `never` approval policy with `approval/asked` + `approval/decided` audit events, the project-trust matrix (untrusted projects downgrade `danger-full-access` with a visible notice) and the SSH sandbox provider (`close sandbox ssh`) live in `close-core/src/{sandbox_policy,permissions,project_trust,sandbox_ssh}.rs`; see [docs/v3/SANDBOX-APPROVAL.md](./docs/v3/SANDBOX-APPROVAL.md).

## Known limitations and roadmap

Known gaps in 5.1.x stay listed here — they are not hidden, and they are not the
front-page pitch. Items labelled **roadmap** are tracked for upcoming releases;
those also labelled **good first issue** are scoped for new contributors:

- **Local daemon scope**: `close serve` is a local TCP NDJSON daemon (protocol 1.2: `authenticate` then `hello`, `/healthz`, `/readyz`, `/version`; `serve.db` persists sessions, queue and turn event logs). There is no Unix-socket listener; approval waits do not survive a restart; the event log has no ring eviction. The GUI still hosts its own in-process runtime; `close attach` talks to a running app.
- **No IDE extension** (VS Code / JetBrains). LSP support is client-side symbol lookup only. — **roadmap** · **good first issue**: a thin LSP-backed editor client.
- **No remote extension store**: plugins install from local files or a local `index.json` market index (hash-checked, no remote fetch); skills and MCP servers are configured locally. The GUI has local Services/plugins and MCP managers. — **roadmap**: community-run, local plugin index tooling (no remote fetch).
- **Automation residue**: schedule time zones are fixed offsets plus a common IANA-name offset table (no full tzdata/DST transitions); RRULE is a bounded subset (SECONDLY/BYSECOND/BYYEARDAY/BYWEEKNO are rejected); `workflow` is a declarative JSON DAG (agent/tool/shell/map), not a JS/PTC sandbox runtime; webhook rule secrets are stored in plaintext in a local JSON file and delivery is at-least-once. — **roadmap** · **good first issue**: move webhook secrets to the OS keychain instead of plaintext JSON.
- **External sub-agents** (`stream-json`, `app-server`, `acp`, `agent-sdk`) require the matching CLI installed on this machine; the protocol path is end-to-end tested against mock binaries, not every third-party CLI version.
- **ACP residue**: no per-session MCP mount and no image/audio prompts; the TypeScript SDK has not been runtime typechecked/tested on this machine (no Node/npm).
- **`close web` residue**: no PWA manifest/service worker; TLS automated tests are manual smoke only.
- **Documents**: LibreOffice/poppler external renderers were not installed on the build machine, so only the typed `OFFICE_UNAVAILABLE` path was verified; the built-in preview is HTML/text (ASCII preview font; CJK is placeholder glyphs).
- **`run_code`** runs each call in a fresh JS context; variables/functions do not persist between calls.
- **One-shot `close ask`** exits after its turn, so `bg_*` jobs do not survive across processes (GUI/TUI are long-lived). All automation flags are available: `--json`, `--output-schema`, `-C/--cd`, `--sandbox`, `--profile`, `--permission-mode`, `--approval-policy`, `--add-dir`, `--session-id`.
- **TUI command surface** has 33 slash commands with Tab completion and `/help <command>`; it remains compact and is not remappable.
- **Kernel sandbox boundaries**: Windows ACL enforcement is reported as `partial` (hard-link, unconfined-read and AppContainer-ACL limits) and Landlock ABI 1–2 is `partial`; Linux without bwrap/Landlock, macOS without `sandbox-exec` or Windows without the runner fail closed. PTY support in `unified_exec` is limited to the opt-in `platform-native` feature + Unix builds. — **roadmap** · **good first issue**: Landlock ABI 3+ and Windows ACL `full` enforcement.
- **No native desktop notifications / tray badges**; sounds and in-app chips exist.
- **Legacy Close mode**: the old Close conversation mode is disabled in the GUI; its CLI shims (`close close`, `close item`) remain for compatibility and are superseded by Atelier. Atelier parallelism covers concurrent Artisan turns only; verification, Inspector, repair and landing run deterministically after join, and two driver processes driving one mission concurrently are unsupported. — **roadmap**: isolated worktrees per writable contract.
- **Update signing and installers**: macOS builds are ad-hoc signed (not notarized), Windows builds use a self-signed certificate; distribution trust still relies on the configured manifest signing key. The macOS `app-bundle-zip` update asset is produced beside the DMG; the Linux and Windows update units are standalone CLI executables, and the manual installers stay manual. — **roadmap** · **good first issue**: notarized macOS builds and a real Windows code-signing certificate.
- **Linux / Windows-ARM targets remain `verified = false`**: `linux-x86_64`, `linux-aarch64` and `windows-aarch64` are `verified = false` in `build/targets.toml`; a Linux x86_64 archive was built for 5.3.0 but not end-to-end verified, and building these targets from source needs `--allow-unverified` (see [docs/PLATFORM-PORTS.md](./docs/PLATFORM-PORTS.md)) — **roadmap** · **good first issue**: complete real end-to-end builds and smoke tests, then mark the targets verified.

See [docs/CAPABILITY-MATRIX.md](./docs/CAPABILITY-MATRIX.md) for the capability-by-capability status table and the review roadmap.

## CLI quick reference

Run `close <command> --help` for exact flags. Common commands:

| Command | Purpose |
|---|---|
| `close` | Open the TUI (interactive terminal UI) |
| `close app` | Open or focus the desktop GUI |
| `close attach [--ps] [--json]` | Attach to a running app's runtime / list its sessions |
| `close ask [OPTIONS] <TASK>` | One-shot agent turn (`--steps`, `--provider`/`--profile`, `--trace`, `--wire`, `--base-url`, `--model`, `--reasoning`, `--session`/`--session-id`, `--json`, `--output-schema`, `-C/--cd`, `--sandbox`, `--permission-mode`, `--approval-policy`, `--add-dir`) |
| `close tools [--all]` | List model-facing tools / full descriptions |
| `close models list\|discover\|add\|use\|remove` | Manage model profiles |
| `close providers` | Discover configured and local providers |
| `close settings show\|set` | Read or change the same settings the GUI shows |
| `close session list\|new\|show\|rename\|pin\|unpin\|delete\|truncate\|fork\|revert\|archive\|unarchive\|search\|deliverables\|log\|telemetry\|replay\|recover` | Conversation management, search, event log, telemetry, deliverables, replay/recovery |
| `close export --session <id> --format json\|md` | Export a session |
| `close changes [--recent N] [--json]` | What recent turns changed |
| `close undo [TASK] [--path P] [--json]` | Undo journaled changes |
| `close plan [--session ID] [--json]` | Show the plan/todo list of a conversation |
| `close jobs [--session ID] [--json]` | Background jobs |
| `close files ls\|cat` | Browse the workspace files panel sees |
| `close sandbox show\|check\|ssh` | Show/test the capability policy; run a confined command over SSH |
| `close permission show\|catalog\|use` | Permission presets (read-only / workspace-write / danger-full-access) |
| `close trust list\|show\|set\|clear` | Per-project trust matrix |
| `close services` | Service registry, plugin lifecycle states, profile layers, config HMR |
| `close memory list\|add\|search\|remove` | Long-term memory store |
| `close schedule list\|view\|create\|edit\|delete\|run\|tick\|history` | Durable scheduled tasks |
| `close goal show\|create\|edit\|pause\|resume\|complete\|block\|clear\|drive` | Persistent session goals |
| `close team enable\|disable\|list\|create\|show\|update\|claim\|complete\|release\|reopen\|delete` | Shared team task board |
| `close workflow save\|run\|list\|show\|delete\|runs\|ralph` | Declarative workflow DAGs and ralph loops |
| `close automation [schedules\|goals\|team\|workflows\|webhooks] [--json]` | Overview of scheduled tasks, goals, team tasks, workflows and webhooks |
| `close webhook create\|edit\|delete\|test\|trigger\|notifications\|read\|list` | Webhook rules and outbound endpoint tests |
| `close serve` | Local TCP daemon (close-app-server 1.2, serve.db queue) |
| `close sdk` / `close acp` / `close web` | Stdio JSON-RPC SDK host, ACP agent, browser UI |
| `close auth status\|set` | Local credential references (env/keyring/file) |
| `close office convert\|render\|recalculate` | Document conversion / preview render / spreadsheet recalc |
| `close allowlist list\|add\|remove` | Permanent safety allowlist |
| `close advisor status\|ask\|use\|on\|off` | Advisor configuration and manual consult |
| `close skill list\|show\|validate` | Skill packs |
| `close plugin add\|install\|list\|remove\|info\|keygen\|sign\|search\|detail\|update\|enable\|disable\|source\|status` | Local WASM/manifest plugins and local market index |
| `close mcp serve\|list\|add\|remove\|enable\|disable\|probe\|tool\|resources` | MCP server, local server config, per-tool toggles, resources |
| `close tasks [--all] [ID]` | Tasks running in other conversations |
| `close usage [--days N] [--json]` | Local token-usage ledger |
| `close update check\|install\|sign` | Manifest-signed self-update (Ed25519 manifest + sha256; installers ad-hoc/self-signed) |
| `close item list\|show\|new\|dispatch` | Legacy Close items (compatibility only; use `close super` / `close mission`) |
| `close close [GOAL] [--status] [--wait] [--json]` | Legacy Close conversation from the CLI (compatibility only; use `close super`) |
| `close super <goal> [--json] [--no-verify] [--rework N] [--max-parallel N] [--approve-risk Lt] [--offline]` | Atelier mission: Frame → Forge → Prove → Land → Distill |
| `close mission new <goal> --contracts FILE` | Create an Atelier mission with explicit frozen contracts from JSON |
| `close mission list\|show\|dag\|deliverables\|approve\|read\|events\|pause\|resume\|stop\|promotions` | Atelier mission views and controls (DAG, evidence, budget, deliverables, approvals) |
| `close doctor [--json]` | CLI/app/launcher wiring check with copyable next steps |
| `close completions bash\|zsh\|fish` | Print a shell completion script |
| `close self-test`, `close eval`, `close fix`, `close map`, `close evolve` | Runtime health, evals, bounded repair loop, repo map, self-evolution demo |

## GUI tour

- **Top bar**: chat title, connection chip, sub-agent and background-job chips, update chip, context-usage chip, model chip, reasoning chip/effort selector, changes counter, terminal/deliverables/workspace/settings buttons.
- **Sidebar**: brand, new task menu (**Close Agent** normal chat or **Atelier**), the **Atelier** entry (mission workspace), new folder, categories, full-text search box (titles + message bodies, jump to hit), session list with kinds and pin/archive/delete actions, usage and settings.
- **Command palette and help**: press **Ctrl+K** for the command palette (filter in English or Chinese, run actions including export as JSON/Markdown), **?** for the help/shortcuts overlay, **Esc** to close; **Ctrl+Enter** sends, **Enter** / **Shift+Enter** inserts a newline (shortcuts are ignored during IME composition).
- **Theme**: the top bar offers **light / dark / follow-system** themes (`#set-theme`); the choice is persisted and follow-system reacts to OS appearance changes, with dark styling applied through CSS variables.
- **Settings tabs (9)**: Models, Usage, General, Safety, Advisor, Tools, Image generation, Services, Memory. Image generation has its own endpoint/model/key and is independent of the chat model; Services shows the service registry, plugin lifecycle, profile layers and config HMR; Memory lists/searches/adds/deletes long-term memories; Safety includes permission presets, project trust, keychain actions, outbound network policy and approval rules.
- **Composer**: attachment button, Plan/Do segmented switch, multi-line input, Send/Stop (Cancel unconfirmed state if the stop cannot be confirmed), suggestion chips on the empty screen.
- **Workspace panel** (right side): Browser, Files, Canvas, Side chat, Terminal · Review, Sub-agents.
- **Empty/error states**: boot guard covers splash failures; session load failure has an exportable retry; error lists collapse with details.

## Data and configuration locations

| Location | Contents |
|---|---|
| `~/.close-code/config.toml` | Profiles, vendors, tool/safety settings (plaintext keys only if you chose plaintext) |
| `~/.close-code/mcp.json` | MCP servers |
| `~/.close-code/skills/` | User skill packs |
| `~/.close-code/plugins/` | WASM plugins and signing keys |
| `~/.close-code/tools/` | Persisted self-evolved tools |
| `~/.local/share/close/` (macOS/Linux), `%LOCALAPPDATA%\Close\` (Windows) | SQLite session DB, journal, trash, attachments, plans, logs |

`CLOSE_CODE_HOME` overrides the config root; `CLOSE_CODE_DATA_DIR` overrides the data root. Close Agent's own data directories are protected from tool writes.

## Documentation

- [docs/USER_MANUAL.md](./docs/USER_MANUAL.md) — task-oriented user manual (GUI, TUI, CLI, safety, troubleshooting)
- [docs/CAPABILITY-MATRIX.md](./docs/CAPABILITY-MATRIX.md) — capability-by-capability status with gaps and evidence
- [docs/ARCHITECTURE.md](./docs/ARCHITECTURE.md) — crate layers, runtime model, invariants
- [docs/SKILLS.md](./docs/SKILLS.md) — skill pack format and CLI
- [docs/PLATFORM-PORTS.md](./docs/PLATFORM-PORTS.md) — platform-specific boundaries
- [docs/v3/INSTALL.md](./docs/v3/INSTALL.md) — install, keychain prompts, uninstall/rollback, known limits
- [BUILD.md](./BUILD.md) — build prerequisites and runtime manifest
- [docs/CLI-GUI-PARITY-5.1.1.md](./docs/CLI-GUI-PARITY-5.1.1.md) — Atelier CLI/GUI parity matrix (mission create/DAG/evidence/budget/deliverables/approve/settings)
- [CHANGELOG-5.3.0.md](./docs/CHANGELOG-5.3.0.md) — 5.3.0: prompt charters simplified to principles with paper basis and pure ASCII model-visible text, conversation history kept across model switches with a fully synced terminal status bar, persisted sandbox tier, two-form task list with fold-follow and one-key Atelier stop, formula-driven Atelier GUI redesign with mission stop/pause/resume, polished terminal front end and CLI/TUI-GUI parity
- [CHANGELOG-5.2.2.md](./docs/CHANGELOG-5.2.2.md) — 5.2.2: model edit sheet no longer flashes the Model name field (removed the legacy form-flash highlight and its removal timer)
- [CHANGELOG-5.2.1.md](./docs/CHANGELOG-5.2.1.md) — 5.2.1: model settings fixes (saved rename, stable selection highlight), per-profile context window isolation in CLI, folded plans in the terminal transcript, two brief charter principles on interface contracts and keeping checks honest
- [CHANGELOG-5.2.0.md](./docs/CHANGELOG-5.2.0.md) — 5.2.0: dual-charter prompts (Set A single normal charter + Set B Atelier core and per-role cards), forced-verification gates retired, four-element tool contracts and cross-wire tool parity
- [CHANGELOG-5.1.1.md](./docs/CHANGELOG-5.1.1.md) — 5.1.1: organization renamed to NullVektor (name collision notice in NOTICE.md), Atelier promoted to the formal local autonomy/orchestration mode replacing the retired Close mode in the GUI (CLI/help/i18n/docs/prompts synced), Atelier mission workspace entry + regression fixes, all-surface 5.1.1 version
- [CHANGELOG-5.1.0.md](./docs/CHANGELOG-5.1.0.md) — 5.1.0: TUI transcript keeps prose, thinking and tool blocks in true arrival order; Ctrl+C commits the interrupted turn once; Atelier P1-P5 (contract bundles and bounded mission reads, parallel leases with write-set locks, deeper Prove gates and transactional land, Archivist/risk tiers/offline profiles, legacy bridge, GUI mission view)
- [CHANGELOG-5.0.0.md](./docs/CHANGELOG-5.0.0.md) — 5.0.0: CLI runs Close mode without any GUI process, Close leaves Beta, Atelier local Super Agent P0 (`close super`), live folded activity summaries with persistent expand, undefined-event model narration, restored thinking-stream fade, English-only CLI and all-platform auto-update
- [docs/ATELIER.md](./docs/ATELIER.md) — Atelier paradigm: contracts, append-only ledger, deterministic acceptance checks, witness-driven repair, recovery and roadmap
- [CHANGELOG-4.5.0.md](./docs/CHANGELOG-4.5.0.md) — 4.5.0 prompt slimming (≥40% shorter model-visible system prompts and wire contracts), unified release/update configuration (dhs98800-droid/close-agent-releases), macOS app-bundle update asset, latest thinking-effort dialects, personal-path cleanup
- [CHANGELOG-4.4.0.md](./docs/CHANGELOG-4.4.0.md) — 4.4.0 model-visible prompt relaxation (≥40% shorter), unified release/update configuration (dhs98800-droid/close-agent-releases), latest thinking-effort dialects for major vendors, workspace-wide version bump and personal-path cleanup
- [CHANGELOG-4.3.1.md](./docs/CHANGELOG-4.3.1.md) — 4.3.1 CLI TUI fixes: thinking blocks follow each tool call in arrival order (live, close ask text output and session replay), tool row/payload ellipsis adapts to the live terminal width and resize on every platform
- [CHANGELOG-4.3.0.md](./docs/CHANGELOG-4.3.0.md) — 4.3.0 GUI approval binds the real tool call, Close unified pause and openable task table, CLI/GUI thinking display and Markdown rendering, CLI hides GUI-only visualization tools, documentation cleanup and NullVektor copyright
- [CHANGELOG-4.2.2.md](./docs/CHANGELOG-4.2.2.md) — 4.2.2 cross-platform file drag-and-drop: native Tauri drop paths on Windows/macOS/Linux, folders/Unicode/Windows paths, HTML5 browser fallback, DMG delivery (no DMG ZIP)
- [CHANGELOG-4.2.1.md](./docs/CHANGELOG-4.2.1.md) — 4.2.1 credential-slot fix: a newly saved key is no longer overwritten by a stale legacy key slot; GUI/CLI mirroring and cache consistency-recovery & status fixes, DMG+ZIP delivery
- [CHANGELOG-4.2.0.md](./docs/CHANGELOG-4.2.0.md) — 4.2.0 CLI/GUI settings and command-surface parity, Close (Beta) polish, screenshot-tool residual notes
- [CHANGELOG-4.1.1.md](./docs/CHANGELOG-4.1.1.md) — 4.1.1 CLI split-import compile fix (non-Unix cfg), neutral third-party naming cleanup across the source tree, docs/gates alignment
- [CHANGELOG-4.1.0.md](./docs/CHANGELOG-4.1.0.md) — 4.1.0 close-core mega-file split into modules (max source file under 10,000 lines) + smart skill routing (bilingual triggers, hint/auto/off, one skip nudge, CLI/GUI visibility)
- [CHANGELOG-4.0.4.md](./docs/CHANGELOG-4.0.4.md) — 4.0.4 CLI/GUI map max_tokens, temperature and every Config runtime field through one shared mapper
- [CHANGELOG-4.0.3.md](./docs/CHANGELOG-4.0.3.md) — 4.0.3 CLI honors [tools] max_turn_secs (0 = no deadline) and reports failed turns as failures
- [CHANGELOG-4.0.2.md](./docs/CHANGELOG-4.0.2.md) — 4.0.2 video/audio multimodal input + read_media, Close-mode jitter fix, todo-zero CLI/document pass
- [CHANGELOG-4.0.1.md](./docs/CHANGELOG-4.0.1.md) — 4.0.1 model-surface English + UI polish release
- [CHANGELOG-4.0.0.md](./docs/CHANGELOG-4.0.0.md) — 4.0.0 integration candidate (10 reference-parity branches merged)
- Older `CHANGELOG-*.md` files — dated release history kept in the development tree (not shipped in the neutral source package)

## Contributing and development

Start with [CONTRIBUTING.md](./CONTRIBUTING.md), [AGENT_ATLAS.md](./AGENT_ATLAS.md) (directory/module map) and [docs/README.md](./docs/README.md) (documentation index). Engineering records, the automation/protocol/install docs and subsystem references live under `docs/v3/`, `docs/subsystems/` and `docs/cli/`; raw audit logs under `docs/evidence/` stay in the development tree only. Project governance and trademark rules are in [GOVERNANCE.md](./GOVERNANCE.md) and [TRADEMARK.md](./TRADEMARK.md); the ICLA is in [CONTRIBUTING.md](./CONTRIBUTING.md#contributor-license-agreement-icla).

## Organization

Close Agent is developed and maintained by **NullVektor**. The GitHub account **dhs98800-droid** is the project lead's account: the BDFL of NullVektor (the "N team"), acting through NullVektor; this repository is operated by that account on behalf of the organization. The organization was formerly known under a different name; because that name was already in use by another organization / partner, the organization was formally renamed to **NullVektor** and all copyright, authorship and licence notices were updated. See [NOTICE.md](./NOTICE.md) § *Organization & ownership* for the full notice.

## License

Copyright (c) 2026 NullVektor.

Close Agent is dual-licensed under either of

- [Apache License, Version 2.0](./LICENSE-APACHE)
- [MIT license](./LICENSE-MIT)

at your option.
