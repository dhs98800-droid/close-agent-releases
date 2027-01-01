# Close Agent — User Manual (5.3.x)

> **Version**: 5.3.x (exact build version: `close --version`)
> **Audience**: end users of the desktop GUI, terminal TUI and `close` CLI
> **Scope**: what this build actually does. Known gaps are listed in [§13](#13-known-limits-and-gaps); the capability matrix lives in [CAPABILITY-MATRIX.md](./CAPABILITY-MATRIX.md).

## Contents

1. [Quick start](#1-quick-start)
2. [GUI tour](#2-gui-tour)
3. [Models and configuration](#3-models-and-configuration)
4. [Sessions and search](#4-sessions-and-search)
5. [Chat, tools and context](#5-chat-tools-and-context)
6. [Safety and approvals](#6-safety-and-approvals)
7. [Changes, undo and deliverables](#7-changes-undo-and-deliverables)
8. [Workspace panel](#8-workspace-panel)
9. [Plans, advisor and Atelier](#9-plans-advisor-and-atelier)
10. [Skills, MCP, plugins and LSP](#10-skills-mcp-plugins-and-lsp)
11. [CLI and TUI reference](#11-cli-and-tui-reference)
12. [Data, updates and troubleshooting](#12-data-updates-and-troubleshooting)
13. [Known limits and gaps](#13-known-limits-and-gaps)
14. [FAQ](#14-faq)

---

## 1. Quick start

### Install

- **macOS**: open `Close-Agent-<ver>-macOS-arm64.dmg`, drag **Close Agent** to `/Applications`. The build is ad-hoc signed (not notarized): on first launch allow it in **System Settings → Privacy & Security**, or run `xattr -dr com.apple.quarantine "/Applications/Close Agent.app"`. Allow the keychain prompt on first use; re-installing re-asks because the signature changes.
- **Windows**: run `Close-Agent-<ver>-Setup.exe`. Public builds use a self-signed Authenticode certificate, so SmartScreen may warn — **More info → Run anyway**.
- **From source**: see [../BUILD.md](../BUILD.md); fill `build/runtime-manifest.toml` (the build tells you what is missing), then run `bash build.sh` or `.\build.ps1`. Linux targets are declared in the build config; see [PLATFORM-PORTS.md](./PLATFORM-PORTS.md) for platform boundaries.

### First run

1. Start the desktop app from your launcher or with `close app` in a terminal. Bare `close` in a terminal opens the TUI instead.
2. Open **Settings → Models**. Use the model form to add a profile (base URL, API key, model id, optional vendor preset/wire format), or run `close models discover` / `close models add` from the CLI. The first-run wizard can probe local runtimes (Ollama, LM Studio, llama.cpp, vLLM, SGLang, LocalAI, MLX, Jan), test a custom endpoint with real Test connection, pick the workspace, and starts with the safe default (`balanced` autonomy + `workspace` sandbox); you can skip it and configure models later.
3. Pick a workspace folder in **Settings → General**. File tools are bounded by this root under the default `workspace` sandbox mode.
4. Type a task and press **Ctrl+Enter** to send. **Enter** adds a newline. Use the **Plan / Do** switch left of the composer: Plan hides side-effecting tools; Do executes.
5. Optional: switch the top-bar model chip or reasoning chip/effort selector at any time.

---

## 2. GUI tour

- **Top bar**: chat title, reconnecting chip, sub-agent chip, background-jobs chip, update chip, hanging-process chip with Kill, context-usage chip, model chip, reasoning chip + effort select, theme selector (**light / dark / follow system**), changes counter, and buttons for Terminal, Deliverables, Workspace and Settings.
- **Sidebar**: brand, **New task** menu (**Close Agent** = normal chat; **Close** = Beta orchestration mode), **New folder**, category chips (All/Code/Doc/Debug/Design/Data/Other), search box (full-text over titles and message content, with jump-to-message), conversation list, and footer buttons for Usage and Settings.
- **Settings tabs** (9): **Models**, **Usage**, **General**, **Safety**, **Advisor**, **Tools**, **Image generation**, **Services**, **Memory**.
  - Model profile form with vendor presets, custom vendor presets, wire format (`openai`/`anthropic`/`gemini`), thinking dialect, context window, vision, reasoning effort and profile management.
  - Usage: local token ledger and chart.
  - General: workspace directory, sub-agent cap, Python interpreter, max steps, search endpoints, sounds, task-list FAB, automatic updates and update signing key.
  - Safety: OS keychain actions, outbound network tier and allowlist, absolute protection, sandbox mode, approval tier, risk judge, judge/approval timeouts, turn time limit, risk categories, safety allowlist, permission allow/deny rules, permission presets and the per-project trust matrix.
  - Advisor: enable a second model, choose its profile, apply.
  - Tools: self-evolved tools quota/log/list.
  - Image generation: independent endpoint (`/images/generations`), model, write-only API key, optional size, Save and Test connection.
  - Services: live service registry, plugin lifecycle states, bundle/patch profile layers, config HMR watcher status and "Reload config now" (`GET /api/services`, `POST /api/profile/reload`).
  - Memory: long-term memory list/search/add/delete across all scopes (`GET /api/memory`, `POST /api/memory`, `POST /api/memory/delete`).
- **Command palette and help**: **Ctrl+K** opens the command palette (filter in English or Chinese, run actions including exporting the conversation as JSON or Markdown); **?** opens the help/shortcuts overlay; **Esc** closes whichever overlay is open. **Ctrl+Enter** sends, **Enter** / **Shift+Enter** adds a newline. Shortcuts and Enter are ignored while an IME composition is open.
- **Theme**: choose **light**, **dark** or **follow system** from the top bar. The choice is persisted and follow-system reacts to OS appearance changes.
- **Composer**: attach button, Plan/Do switch, multi-line input, Send/Stop (a Stop whose outcome cannot be confirmed stays on Stop with an explanation), suggestion chips on the empty screen.
- **Settings/error states**: config parse errors show a one-line conclusion with details behind **Show**; keychain failures are listed per model with **Retry keychain** / **Enter the key again**; session-list load failures show a retry button; boot failures are reported by the boot guard.

---

## 3. Models and configuration

Configuration lives in `~/.close-code/config.toml` (override the root with `CLOSE_CODE_HOME`). Unknown fields from older versions are ignored; there is no migration step.

```toml
[[profiles]]
name = "Default endpoint"
base_url = "https://api.example.com/v1"   # or a local endpoint such as http://127.0.0.1:11434/v1
api_key = "sk-..."          # optional when api_key_env/api_key_ref is used; keychain-backed via api_key_ref
api_key_env = "PROVIDER_API_KEY"  # read the key from this environment variable
headers = { "X-Team" = "local" }   # optional extra request headers
model = "example-model"
wire_api = "openai"         # openai | anthropic | gemini | gateway; empty = openai
thinking_wire = "auto"      # auto | a dialect id (full list: close providers wire_options)
reasoning = "auto"          # off | on | auto
effort = "high"             # low | medium | high | max (only tiers the dialect accepts)
context_window = 128000

# Optional custom OpenAI-compatible gateway (referenced by wire_api = "gateway")
[[gateways]]
name = "team-gateway"
base_url = "https://gateway.example.com"
path = "/v1/chat/completions"
auth_header = "Authorization"
auth_prefix = "Bearer "
api_key_env = "GATEWAY_API_KEY"
headers = { "X-Team" = "local" }
models_path = "/v1/models"
```

Every profile is wired through one generic provider layer: OpenAI-compatible, Anthropic and Gemini wires plus user-declared gateways. No provider has a built-in default binding or a dedicated channel; every wire family, local runtime and custom gateway is configured the same way.

- **Model commands**: `close models list`, `close models discover`, `close models add`, `close models use <name>`, `close models remove <name>`. `close providers` lists configured providers plus local providers detected on this machine.
- **Local and self-hosted endpoints**: Close Agent bundles no inference engine. Any OpenAI/Anthropic/Gemini-compatible endpoint works. Presets/detection cover Ollama, LM Studio, llama.cpp, vLLM, SGLang, LocalAI, MLX and Jan; the server you start controls context size, residency and thinking flags. Close Agent sends no reasoning override to loopback/LAN endpoints.
- **Custom vendors**: add `[[vendors]]` presets (or use Settings → Models → Custom vendors) with id, label, host needles, kind, wire, context window, vision, default effort and allowed effort subset. A profile can inherit or override its thinking wire.
- **API keys**: the app can store keys in the OS keychain (Settings → Safety). The keychain is read/migrated only on explicit user action; if a key cannot be read the panel shows each model's reason and offers retry or refill. Plaintext keys in `config.toml` also work and can be moved to the keychain later. Keys are never echoed back by the settings API.
- **Usage**: **Settings → Usage** or `close usage --days 30 [--json]`. Values come from provider usage fields; when a local endpoint reports none, completion tokens are estimated.
- **Image generation**: configure separately in **Settings → Image generation**. It never reuses the chat endpoint; blank means unconfigured and image tool calls fail cleanly rather than calling the chat model.

---

## 4. Sessions and search

- Conversations are stored in the SQLite database under the data root. The GUI loads the newest page and loads older pages on demand.
- Sidebar actions: open, rename, pin/unpin, delete (keeps journal/trash for undo), archive/unarchive, move to folder, category, multi-select batch delete.
- CLI: `close session list|show|new|rename|pin|unpin|delete|truncate|fork|revert|archive|unarchive|search`. `fork` copies at a message boundary; `revert` restores before a message and keeps a backup fork.
- **Search**: the sidebar search box and `close session search` search both conversation titles and message bodies via SQLite FTS5 (`message_fts`, trigram) — results show grouped snippets, highlights and a target `message_id`, and clicking a hit jumps to that message. `close session search` supports `--title/--content`, `--archived/--only-archived`, `--since/--until`, `--limit/--offset`, `--json`; `close session show <id> --at <message_id>` opens the matching window. Short (1–2 char) or FTS-syntax-heavy queries fall back to literal LIKE safely; a missing/legacy index is rebuilt or reported as degraded instead of failing.
- `close export --session <id> --format json|md` writes a replayable export; `close ask --session <id> "..."` appends a turn to that conversation.
- **GUI export**: the command palette and each session row menu offer export as JSON or Markdown, using the same server export path as the CLI (`GET /api/sessions/{id}/export`).

---

## 5. Chat, tools and context

### Tools

Run `close tools` to list the shared registry the agent can call: **86 model-visible tools** in the GUI = **68 model-facing built-in tools** + **18 host-surface tools** (`HOST_SURFACE_TOOLS`: `recall`, long-term memory `memory_write`/`memory_search`/`memory_list`/`memory_delete`, `fork_agent` / `delegate_external_agent`, Close orchestration `close_plan`/`close_dispatch`/`close_status`/`close_stop`, `bg_start`/`bg_read`/`bg_append`/`bg_stop`/`bg_list`, `lsp_bridge`, `mcp_bridge`). **91 names are registered** as built-ins (68 exposed, 23 hidden — 4 legacy aliases are re-routed and 19 retired implementations stay callable for older transcripts; read_media is capability-gated and injected only when the model declares video/audio input); configured MCP/plugin tools join the shared registry dynamically. `close tools --all` prints full descriptions. The full schema is also embedded in the prompt and available to the model via `tool_help`. Built-in categories:

| Family | Tools |
|---|---|
| Files | `read_file`, `write_file`, `delete_file`, `apply_patch` (freeform `*** Begin Patch`, multi-file, atomic, path-safe) |
| Search / code intel | `grep_files`, `list_dir`, `find_symbol`, `find_references` (LSP-first, text fallback) |
| Execution | `run_shell` |
| Web / workspace | `web_search`, `fetch_page`, `workspace_open`, `workspace_read`, `workspace_act`, `generate_image` |
| Agent | `spawn_agent`, `ask_user`, `todo_write`, `consult_advisor`, `view_task`, `use_skill`, `tool_help`, `context_budget`, `context_checkpoint`, `new_context_window` |
| Automation | `schedule_create`, `schedule_list`, `schedule_view`, `schedule_edit`, `get_goal`, `create_goal`, `update_goal`, `team_task_create`, `team_task_list`, `team_task_get`, `team_task_update`, `workflow`, `ralph` |
| Terminal | `terminal_open`, `terminal_send`, `terminal_read`, `terminal_signal`, `terminal_close`, `terminal_list` |
| Program | `run_code` |
| Deliverable | `present` |
| Documents | `document_read`, `document_create`, `document_convert`, `document_render`, `document_recalculate` |
| Sessions | `session_search`, `session_event_search`, `session_trace`, `session_event_trace`, `session_event_read`, `list_session`, `list_workspace` |
| Jobs | `job_list`, `job_output`, `job_kill` |

The GUI, `close ask` and the TUI share the same registration path (`close-gui/src/tool_surface.rs`): `close tools` shows `recall`, `memory_write`/`memory_search`/`memory_list`/`memory_delete`, `fork_agent`, `delegate_external_agent`, `close_plan`, `close_dispatch`, `close_status`, `close_stop`, background-job tools; in CLI runs the GUI-only visualization/drawing/panel tools (`present`, `generate_image`, `workspace_*`, `show_image`, `screenshot`) are hidden from the model unless `[tools] cli_gui_tools = "show"`, (`bg_start`, `bg_read`, `bg_append`, `bg_stop`, `bg_list`), configured MCP tools and plugin tools. A one-shot `close ask` process exits when its turn ends, so background jobs only persist in the long-lived GUI/TUI runtimes.

### Streaming and turn endings

- Replies stream in order; independent tool calls run concurrently; a 22 px tool row is expandable into input/output/advice sections.
- Turn endings are explicit: `done`, `needs_input`, `blocked`, `cancelled`, `failed`. Each carries the files/commands/notes the runtime observed; failures include the stage, raw cause and a next-step hint.
- A **turn time limit** (Settings → Safety, default 30 minutes) cancels a runaway turn; finished steps remain and saying "continue" picks the work back up.
- Stop cancels the turn; if the stop cannot be confirmed the UI says so and keeps the Stop button rather than pretending it stopped.

### Context management

- Context usage warns at 70/85/95% through `context_pressure` events; at pressure the runtime compacts: earlier rounds are summarized/dropped/kept according to a reduction ladder, and compaction rows report step, reclaimed tokens, kept/summarized/dropped counts and mode (auto/manual).
- Tools `context_budget`, `context_checkpoint` and `new_context_window` let the model inspect usage, fold the transcript at a subtask boundary, or hand off to a fresh conversation.
- Some turns can use `steer` to add guidance while running; Cancel/Stop works in GUI, TUI and CLI.

---

## 6. Safety and approvals

### Sandbox truth

Every mutating tool passes through one **in-process** capability policy (`close-core/src/sandbox/`): tier (**read-only** / **workspace** / **danger**), writable root, child-program allowlist, screened shell string and scrubbed environment. `close sandbox show|check` reports the active tier and tests one command.

The default build confines child processes with the host **kernel sandbox** on all three desktop platforms: macOS **Seatbelt** (validated SBPL profile via `sandbox-exec`), Linux **bwrap → Landlock** (probe-ordered chain, Landlock applied in `pre_exec`), and Windows **ACL restricted token** (`close-sandbox-runner` + capability SIDs). Platform differences stay in `cfg(target_os)` branches and runtime probes; no backend sits behind a default-off feature. `sandbox::capability()` reports `kernel` only when the probe succeeds; `close sandbox show`, `GET /api/sandbox/status` and Settings show the runner and enforcement (`full` / `partial`). If no backend is usable, confined tool calls fail closed instead of running unconfined. Permission presets, per-session approval policy, project trust and the SSH sandbox are described in `docs/v3/SANDBOX-APPROVAL.md`.

### Approval tiers

| Tier | Behavior |
|---|---|
| `auto` | Derive from the sandbox mode (default) |
| `smart` | Pause high-risk/undecided calls and show an approval card in the conversation |
| `block` | Refuse high-risk calls |
| `off` | No gate (still journaled for undo) |

In smart mode, deterministic risk classes decide known cases; undecided calls go to the risk judge model if enabled, otherwise they are treated as high-risk. A judge timeout falls back to the deterministic table (never loosens the decision). Approval cards wait up to `approval_timeout_secs` (default 600 s) and return an explicit timeout instead of hanging.

### Other safety controls

- **Permission rules**: allow/deny command prefix rules in Settings → Safety (or `CLOSE_PERMISSION_ALLOW` / `CLOSE_PERMISSION_DENY` env). Changes take effect after Close Agent restarts.
- **Safety allowlist**: permanent per-operation rules via `close allowlist list|add|remove` or Settings → Safety.
- **Outbound network**: `off` (no recording/filtering), `log` (default: refuses private networks and link-local metadata for tool egress, records one line per request), `strict` (allowlist only, plus model/image/search/update hosts). Loopback stays reachable.
- **Absolute protection**: Close Agent's own data directories (journal, trash, database, attachments) cannot be modified or deleted by tools.
- **Sensitive files**: `read_file` refuses credential/system paths through the shared path policy.
- **Keychain and config banner**: parse errors are shown as a one-line conclusion with raw details behind **Show**; keychain failures never become a config banner and offer a single retry action per model.

---

## 7. Changes, undo and deliverables

- Every mutating tool writes a pre-image to the journal before touching disk; workspace children get a workspace pre-image before the first child process of a task.
- GUI **Changes** drawer lists recent changes; **Undo** reverts; the deliverables button lists files created/modified/trashed by the conversation.
- CLI: `close changes [--recent N] [--json]`, `close undo [TASK] [--path P] [--json]`. Deletes go to `close_trash/` under the data root and can be restored until purged. TUI has `/undo` and `/redo`.
- Files that cannot be protected (over the size cap, excluded binaries, directory above entry limit) are labeled `? / not counted` with the reason in the tool row instead of claiming a measured diff.

---

## 8. Workspace panel

Right-side tabs:

- **Browser** — embedded browser page; the agent's `workspace_open`, `workspace_read`, `workspace_act` tools act on it.
- **Files** — workspace browser & markdown preview (sanitized), same data as `close files ls|cat`.
- **Canvas** — cards for workspace files.
- **Side chat** — a second conversation with the same workspace and its own history; requests are scoped to its own session id.
- **Terminal · Review** — terminal output and this turn's review list (created/modified/trashed files with lazy diffs).
- **Sub-agents** — live sub-agent groups and output.

Background jobs (from the shared `bg_*` tools, available in GUI/CLI/TUI) appear in the Jobs chip/popover, TUI `/jobs`, and `close jobs [--session ID] [--json]`.

---

## 9. Plans, advisor and Atelier

- **Todo list / plan**: the agent uses `todo_write` for multi-step work. Completing an item requires evidence (observed file change, exit code 0, or read-back). Plan mode shows the plan strip and restricts tools to read-only.
- **Advisor**: a second model that reviews plans, stuck states and risky choices; it never edits files. It must be a different model from the worker — same profile or same model id skips review and records an `advisor_skipped` event with the actual reason (same model, profile missing, provider failure, not configured), shown in the transcript. Configure in **Settings → Advisor** or CLI `close advisor status|ask|use|on|off`.
- **Atelier (local autonomy and orchestration)**: the formal mode for contract-driven local work — Frame → Forge → Prove → Land → Distill with frozen contract cards, executable acceptance checks, an append-only hash-chained ledger, witness-driven repair and a read-only mission workspace. CLI `close super "<goal>"` and `close mission list|show|read|events|pause|resume|stop|promotions`; GUI: the **Atelier** sidebar entry opens the mission workspace (missions, budget bars, contract/witness cards, receipts). The legacy Close conversation mode (items → tasks → brief) is disabled in the GUI; `close item list|show|new|dispatch` and `close close [GOAL] [--status] [--wait] [--json]` remain only as compatibility shims.

---

## 10. Skills, MCP, plugins and LSP

- **Skills**: procedure packs with `SKILL.md` frontmatter under `~/.close-code/skills/<name>/` or `<workspace>/.close/skills/<name>/`. `close skill list|show|validate`; the model sees one line per skill and loads bodies with `use_skill`. See [SKILLS.md](./SKILLS.md).
- **MCP**: put servers in `~/.close-code/mcp.json` (`mcpServers` object; stdio `command`/`args`, SSE/streamable `url`). `close mcp list` checks connectivity and tools; failures are reported and skipped. External clients can use Close Agent's tools through `close mcp serve --stdio` or the bundled `close-mcp`; servers are configured only in the local JSON file.
- **Plugins**: signed WASM plugins (add requires a matching `.sig` and trusted key; `keygen`/`sign` for local development) and manifest plugin directories (skills + MCP + hooks) via `close plugin add|install|list|remove|info|search|detail|update|enable|disable|source|status`. Files live under `~/.close-code/plugins/`; installation sources are local files or a local `index.json` market index (no remote fetch). Settings → Services and the local extensions panel manage installed plugins and their lifecycle; the local MCP drawer manages servers, per-tool toggles and resources (`close mcp add|remove|enable|disable|probe|tool|resources`).
- **Automation and goals**: schedules (`schedule_*` / `close schedule`), goals (`get_goal`/`create_goal`/`update_goal` / `close goal`), shared team tasks (`team_task_*` / `close team`), declarative workflows (`workflow` / `close workflow`), ralph loops (`ralph`), webhook rules (`close webhook`), the consolidated `close automation [schedules|goals|team|workflows|webhooks] [--json]` overview, and the GUI Automation panel or TUI `/automation`.
- **Long-term memory**: `memory_write`, `memory_search`, `memory_list`, `memory_delete`; CLI `close memory list|add|search|remove`; GUI Settings → Memory; a project-memory digest is injected into the system prompt (see [MEMORY.md](./MEMORY.md)).
- **Services and protocols**: `close services`, `close serve` (local TCP daemon, protocol 1.2, durable `serve.db` queue), `close sdk`, `close acp`, `close web`, `close auth status|set`, `close permission`, `close trust`, hidden `close profile|office|hooks|im|subagents`.
- **LSP**: `find_symbol` / `find_references` prefer a detected language server (rust-analyzer, gopls, clangd, typescript-language-server, pyright) and fall back to text search; `CLOSE_LSP=0` forces text fallback.

---

## 11. CLI and TUI reference

### CLI

Run `close --help` or `close <command> --help` for exact flags. Main commands:

| Command | Notes |
|---|---|
| `close` | Interactive TUI on a terminal |
| `close app` | Open/focus the GUI (the only terminal entry to the GUI) |
| `close attach [--ps] [--json]` | Attach to a running app's runtime / list its sessions |
| `close ask [OPTIONS] <TASK>` | One-shot turn: `--steps`, `--provider`/`--profile`, `--trace`, `--wire`, `--base-url`, `--model`, `--reasoning`, `--session`/`--session-id`, `--json`, `--output-schema`, `-C/--cd`, `--sandbox`, `--permission-mode`, `--approval-policy`, `--add-dir` |
| `close tools [--all]` | List model-facing built-in tools / full text |
| `close self-test` | Runtime health and quick self-test |
| `close doctor [--json]` | Check CLI / app versions, bundle resolution, launcher on PATH and profile block; prints next steps |
| `close completions bash\|zsh\|fish` | Print a shell completion script for bash, zsh or fish |
| `close models list\|discover\|add\|use\|remove` | Model profiles |
| `close providers` | Configured + local provider discovery |
| `close settings show\|set` | Same settings as the GUI panel |
| `close session list\|new\|show\|rename\|pin\|unpin\|delete\|truncate\|fork\|revert\|archive\|unarchive\|search\|deliverables\|log\|telemetry\|replay\|recover` | Conversations (search matches titles + message full-text; `show --at <message_id>`; event log / telemetry / replay / recover / deliverables) |
| `close export --session <id> --format json\|md` | Export a session |
| `close changes [--recent N] [--json]` | Recent turn changes |
| `close undo [TASK] [--path P] [--json]` | Undo journaled changes |
| `close plan [--session ID] [--json]` | Plan / todo list of a conversation |
| `close jobs [--session ID] [--json]` | Background jobs |
| `close files ls\|cat` | Workspace files |
| `close sandbox show\|check\|ssh` | Capability policy / test a command / SSH remote sandbox |
| `close permission show\|catalog\|use` | Permission presets |
| `close trust list\|show\|set\|clear` | Project trust matrix |
| `close services` | Service registry, plugins, profile layers, HMR |
| `close memory list\|add\|search\|remove` | Long-term memory |
| `close schedule list\|view\|create\|edit\|delete\|run\|tick\|history` | Scheduled tasks |
| `close goal show\|create\|edit\|pause\|resume\|complete\|block\|clear\|drive` | Persistent goals |
| `close team enable\|disable\|list\|create\|show\|update\|claim\|complete\|release\|reopen\|delete` | Team task board |
| `close workflow list\|show\|save\|delete\|run\|runs\|ralph` | Workflow DAGs |
| `close automation [schedules\|goals\|team\|workflows\|webhooks] [--json]` | Overview of schedules, goals, team tasks, workflows and webhooks |
| `close webhook create\|edit\|delete\|test\|trigger\|notifications\|read\|list` | Webhook rules |
| `close serve` / `close sdk` / `close acp` / `close web` | Daemon, SDK host, ACP agent, browser UI |
| `close auth status\|set` | Local credential references |
| `close office convert\|render\|recalculate` | Office document conversion / render / recalc |
| `close allowlist list\|add\|remove` | Permanent safety allowlist |
| `close advisor status\|ask\|use\|on\|off` | Advisor control |
| `close skill list\|show\|validate` | Skill packs |
| `close plugin add\|install\|list\|remove\|info\|keygen\|sign\|search\|detail\|update\|enable\|disable\|source\|status` | Local plugins and local market index |
| `close mcp serve\|list\|add\|remove\|enable\|disable\|probe\|tool\|resources` | MCP server, local server config, per-tool toggles, resources |
| `close tasks [--all] [ID]` | Tasks in other conversations (shared ledger) |
| `close usage [--days N] [--json]` | Token-usage ledger |
| `close update check\|install\|sign` | Manifest-signed self-update (Ed25519 manifest + sha256) / manifest signing |
| `close super <goal>` / `close mission list\|show\|read\|events\|pause\|resume\|stop\|promotions` | Atelier (formal local autonomy/orchestration mode) |
| `close item list\|show\|new\|dispatch` / `close close [GOAL] [--status] [--wait] [--json]` | Legacy Close mode (compatibility shims; disabled in the GUI) |
| `close eval`, `close fix`, `close map`, `close evolve` | Eval suite, bounded repair loop, repository map, self-evolution demo |

### TUI

Bare `close` opens a three-pane ratatui TUI. Slash commands (44, with Tab completion, `/help <command>` and did-you-mean suggestions): `/quit` (`/q`), `/clear` (`/c`), `/help` (`/h`), `/tools`, `/new`, `/save`, `/sessions`, `/load`, `/rename`, `/delete`, `/settings`, `/model`, `/models`, `/provider` (`/providers`), `/think` (`/reasoning`), `/effort`, `/plan`, `/history`, `/search`, `/compact`, `/changes`, `/jobs`, `/stop`, `/undo`, `/redo`, `/export`, `/worktree`, `/workspace`, `/mcp`, `/allowlist`, `/usage`, `/doctor`, `/automation`, `/atelier`, `/reveal`, `/config`, `/panels`, `/copy`, `/archive`, `/steer`, `/language`, `/inject`, `/followup`, `/cruise`. Keys use Windows names everywhere: **Enter** or **Ctrl+Enter** sends, **Shift+Enter** / **Alt+Enter** inserts a newline, **Ctrl+J** also inserts a newline, **Esc** cancels, `?` shows help; full-width slash commands from Chinese IMEs are accepted.

---

## 12. Data, updates and troubleshooting

### Where data lives

| Path | Contents |
|---|---|
| `~/.close-code/config.toml` | Config (profiles, vendors, settings) |
| `~/.close-code/mcp.json` | MCP servers |
| `~/.close-code/skills/`, `plugins/`, `tools/` | Skills, plugins/signing keys, persisted self-evolved tools |
| `~/.local/share/close/` (macOS/Linux), `%LOCALAPPDATA%\Close\` (Windows) | `close.db`, `close_journal/`, `close_trash/`, attachments, plans, logs |

`CLOSE_CODE_HOME` overrides the config root; `CLOSE_CODE_DATA_DIR` overrides the data root.

### Updates

**Settings → General** has automatic updates (default on), check interval (default 6 h), update source (https `latest.json` or GitHub owner/name; the authoritative repository is `dhs98800-droid/close-agent-releases`) and trusted signing public key. An unsigned or wrongly signed manifest is refused; the manifest is Ed25519-signed and every package is checked by sha256/size, while the installers themselves remain ad-hoc/self-signed. The macOS build produces the `app-bundle-zip` update asset beside the DMG; Linux and Windows ship standalone `close` CLI executables as `executable` update units (`scripts/build-cross-cli.sh`), per `docs/release-format.toml` `[update_assets]`. The manual packages (DMG, `.deb`/`.tar.gz`, Windows `.zip`) are never update units; which update units a given release actually produced is listed in that release's notes and in its `latest.json`. CLI: `close update check`, `close update install` (hands the staged package to the running app's swap helper), `close update sign` (maintainers).

### Troubleshooting

| Symptom | What to do |
|---|---|
| 401 / 403 from the model endpoint | Check the API key, base URL and model id in Settings → Models; rotate the key at the provider and re-save |
| 429 / quota | Wait/retry, lower request rate or switch model/profile |
| "The model endpoint rejected this request" | Read the raw error under Details; check key, model name, balance or wire format (`openai`/`anthropic`/`gemini`) |
| Context limit hit | Start a new turn/window (the model can call `new_context_window`), reduce attachments, or use a larger-context model |
| Keychain prompt repeats after reinstall | Expected with ad-hoc signing; allow the prompt or click **Retry keychain**; choose **Enter the key again** if the entry was removed |
| "N models cannot read their key" | Open Settings → Safety, click **Retry keychain** once, allow the OS prompt |
| Session list empty with a retry button | Backend unreachable or DB read failed; check the app is running and click Retry |
| Update refuses to install | The manifest lacks a valid signature for the configured public key, or download/verify failed; the previous version is restored untouched |
| Search shows a degraded/like fallback notice | Short queries or FTS syntax characters use literal LIKE; a missing or legacy index rebuilds automatically — see §4 |
| `Unknown tool` for `recall` or `bg_start` | Old build; since 3.1.1 `recall`, `bg_*` and Close orchestration tools are on the shared CLI/TUI/GUI surface — run `close tools` to check |
| MCP server missing tools | Its process failed to start or answered badly; `close mcp list` prints the error; startup continues without it |
| Stop button stays on Stop | The stop could not be confirmed; wait or click again — the UI will not claim a false stop |

---

## 13. Known limits and gaps

- **Kernel sandbox limits**: Windows ACL and older Landlock ABIs report `partial` enforcement; a host with no usable backend reports `policy-only` and fails confined calls closed.
- **Local daemon scope**: `close serve` is TCP-only (protocol 1.2 with `authenticate` + `hello`, `serve.db` persisted queue/event log); approval waits do not survive restart and the event log has no ring eviction. `close app` remains the desktop entry; `close attach` talks to a running app; GUI tools require the running app, while Atelier `close super` / `close mission` run fully from the CLI.
- **No IDE extension**; LSP is symbol lookup only.
- **No remote extension store**; plugins/skills/MCP are installed from local files, with a local `index.json` market index for plugins (no remote fetch).
- **Automation limits**: schedule time zones use fixed offsets plus a table of common IANA names (no full tzdata/DST transitions); RRULE is a bounded subset (SECONDLY/BYSECOND/BYYEARDAY/BYWEEKNO rejected); `workflow` is a declarative JSON DAG (agent/tool/shell/map), not a JS/PTC sandbox runtime; webhook rule secrets are stored in plaintext in a local JSON file and delivery is at-least-once.
- **External sub-agents** (`stream-json`, `app-server`, `acp`, `agent-sdk`) require the matching CLI; protocol paths are verified with mock binaries, not every real third-party CLI version.
- **ACP residue**: no per-session MCP mount, no image/audio prompts; TS SDK not runtime typechecked/tested on this machine (no Node/npm).
- **Web residue**: no PWA manifest/service worker; TLS automated tests are manual smoke only.
- **Documents**: external LibreOffice/poppler renderers were not installed on the build machine, so only the typed `OFFICE_UNAVAILABLE` path is verified; the built-in preview is HTML/text with an ASCII preview font (CJK is placeholder glyphs).
- **`run_code`** runs each call in a fresh JS context (no state across calls).
- **One-shot `close ask`** cannot keep `bg_*` jobs alive after its turn; all automation flags (`--json`, `--output-schema`, `-C`, `--sandbox`, `--profile`, `--permission-mode`, `--approval-policy`, `--add-dir`) are implemented and tested.
- **TUI has 44 slash commands** (with `/changes`, `/automation`, `/steer`, `/inject`, `/followup`, `/cruise`, `/language`, `/panels`, `/worktree`); compact and not remappable.
- **PTY in `unified_exec`** only on platform-native + Unix builds.
- **No native desktop notifications / tray badges**.
- **Legacy Close mode**: disabled in the GUI (no Close entry, tab or task rail); its CLI commands remain as compatibility shims and are superseded by Atelier. Atelier parallel Artisan turns only overlap execution; verification, Inspector, repair and landing run deterministically after join.
- **Update trust**: macOS builds are ad-hoc signed (not notarized), Windows builds self-signed; update manifests still depend on the configured trusted signing key.

## 14. FAQ

**Q: Does Close Agent work fully offline?**  
A: Local features (sessions, journal, undo, files, plan ledger) are local. Model calls go to the endpoint you configure; tool egress can be restricted with Settings → Safety → Outbound network (`log` default or `strict` allowlist). `close update` is the only other network user and only runs when configured.

**Q: Can I use it only from the terminal?**  
A: Yes for chat/TUI/CLI, sessions, full-text search, files, undo, models, skills, plugins, MCP server, export, usage, Atelier (`close super` / `close mission`) and the shared tool surface (`recall`, `bg_*`, orchestration tools). GUI panels and the legacy Close compatibility shims require the running desktop app.

**Q: How many tools does the agent see?**  
A: `close tools` lists the shared registry: 86 model-visible tools in the GUI = 68 model-facing built-ins + 18 host-surface tools (`recall`, `memory_write`/`memory_search`/`memory_list`/`memory_delete`, `fork_agent`, `delegate_external_agent`, Close orchestration `close_*`, `bg_*`, `lsp_bridge`, `mcp_bridge`), with 91 built-in names registered (4 legacy aliases + 19 retired implementations stay callable; read_media is injected on the wire only when the model declares video/audio input) and configured MCP/plugin tools joining dynamically — the same path used by GUI, `close ask` and the TUI. Use `close tools --all` or `tool_help` for schemas.

**Q: Where is my API key stored?**  
A: Either the OS keychain (Settings → Safety; written by the app) or plaintext in `~/.close-code/config.toml`. The settings API never returns the key value; the installer never contains it.

**Q: Why does Gatekeeper/SmartScreen warn on macOS/Windows?**  
A: macOS builds are ad-hoc signed (not notarized); Windows builds use a self-signed certificate. See install steps in §1 and [v3/INSTALL.md](./v3/INSTALL.md).

**Q: How do I uninstall?**  
A: Quit the app, remove **Close Agent** from Applications/Programs. Data remains in `~/.close-code` and the data root unless you delete those folders.

**Q: Why is "Close" labelled Beta?**  
A: Close is the items → tasks → brief orchestration mode on top of the normal Close Agent chat; its dispatch path requires the running desktop app and its UI is still evolving.
