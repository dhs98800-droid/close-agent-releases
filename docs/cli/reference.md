# CLI reference

The command table is defined by clap in `close-cli/src/main.rs`. This page
groups the commands by purpose and notes which ones are scriptable.

## Agent and inspection

| Command | Purpose |
|---|---|
| `close ask <task>` | Run one agent turn (mock provider by default); flags select provider/profile, steps, wire, model, reasoning and session, and automation flags `--json`, `--output-schema`, `-C/--cd`, `--sandbox`, `--permission-mode`, `--approval-policy`, `--add-dir` |
| `close tools` | List the shared tool surface (`--all` prints full descriptions; `--guard` shows guard rules); `tools stored` lists persisted self-evolve tools and `tools delete <name>` removes one |
| `close providers` | Discover configured and local model providers |
| `close models` | Manage model profiles: list, discover, add, edit, use, remove; add `close vendor list\|set\|delete` for custom vendor presets and `close image show\|set\|test` for the image endpoint |
| `close usage` | Show the local token-usage ledger |
| `close map [dir]` | Print file → symbol → dependency map and its cost |
| `close eval` | Run the offline eval suite and print a JSON report |
| `close fix` | Bounded repair loop for a failing test suite |
| `close self-test` | Runtime health check |

## Safety and changes

| Command | Purpose |
|---|---|
| `close sandbox show` | Active tier, capability, runner, enforcement, trust/preset |
| `close sandbox check` | Run one command through the sandbox and report ALLOWED/DENIED |
| `close sandbox ssh` | Confine and run a command on a remote host over SSH |
| `close permission show\|catalog\|use\|rules` | Permission presets (read-only / workspace-write / danger-full-access) and the persisted command-prefix allow/deny table (`rules list`, `rules set --allow … --deny …`) |
| `close trust list\|show\|set\|clear` | Per-project trust matrix |
| `close undo` | Roll back file changes from recent turns |
| `close changes` | List what recent turns changed |
| `close plan` | Show the plan / todo list of a conversation |
| `close jobs` | List background jobs |
| `close allowlist` | Inspect or change permanently allowed safety rules |
| `close net status\|egress` | Outbound network mode, allow list, limits and recent egress decisions |
| `close settings show\|set <key> <value>` | Read or write every field the Settings panel writes (models, capabilities, safety, judge, network, search, update, workspace) with the same validation |

## Conversations and workspace

| Command | Purpose |
|---|---|
| `close session` | Conversation actions: list, show, new, rename, pin, unpin, delete, truncate, fork, revert, archive, unarchive, search, deliverables, log, telemetry, replay, recover |
| `close export` | Export a session as JSON or Markdown (the GUI offers the same export from the command palette and session menu via `GET /api/sessions/{id}/export`) |
| `close files` | Browse the workspace file tree |
| `close attach` | Attach to a running app via port/token/pid |
| `close app` | Open or focus the desktop app |
| `close memory list\|add\|search\|remove` | Long-term memory store (add/remove are local writes; search is lexical across scopes) |

## Extensions, automation and Close

| Command | Purpose |
|---|---|
| `close mcp` | Run the MCP server (`serve`) or manage configured MCP servers: list, add, remove, enable, disable, probe, tool (list/enable/disable), resources |
| `close plugin` | Manage WASM plugins and signatures: add, install, list, remove, info, keygen, sign, search, detail, update, enable, disable, source, status |
| `close skill` | List, show and validate `SKILL.md` packs |
| `close evolve` | Demonstrate compile → cache → reuse of a dynamic tool |
| `close tasks` | Tasks running in other conversations |
| `close advisor` | Configure or consult the advisor model |
| `close update status\|download\|cancel\|check\|install\|sign` | Show the running app's update state, start/cancel a download, check the release source, install a staged package or sign a manifest |
| `close item` | Legacy Close items (compatibility only; superseded by Atelier): list, show, new, dispatch [--wait] (local runtime when the app is not running), cancel (one task), stop-all (unified pause), status (todo/in_progress/done) |
| `close close [goal]` | Legacy Close conversation (compatibility only; superseded by Atelier): `--new` creates a fresh one, `--wait` prints the final answer, `--status` prints item, tasks, results and brief |
| `close super <goal>` | Atelier (formal local autonomy/orchestration mode, P0–P5): Frame → Forge → Prove → Land → Distill with a durable ledger, executable acceptance checks, an independent Inspector and bounded Witness-driven repair; `--json` prints the mission record, `--no-verify` skips the Inspector, `--rework N` bounds repair rounds, `--resume` resumes an active mission (same as re-running the goal), `--max-parallel`, `--slice-tokens`, `--approve-risk`, `--offline`, `--pause`, `--stop` |
| `close mission new <goal> --contracts FILE` | Create an Atelier mission with explicit frozen contracts from JSON (`--contracts -` reads stdin; `--workspace DIR`, `--max-tokens`, `--max-checks`, `--wall-secs`, `--json`); `close super "<goal>"` resumes it to forge the contracts |
| `close mission list\|show\|dag\|deliverables\|approve\|read\|events\|pause\|resume\|stop\|promotions` | Atelier mission views and controls (ledger-only, no GUI needed): list, rich show (DAG/evidence/budget/receipts), DAG view, deliverables/results, risk approval, bounded read, events, pause/resume/stop, memory promotions |
| `close schedule` | Scheduled tasks: list, view, create, edit, delete, run, tick, history |
| `close goal` | Persistent goals: show, create, edit, pause, resume, complete, block, clear, drive |
| `close team` | Shared task board: enable, disable, list, create, show, update, claim, complete, release, reopen, delete |
| `close workflow` | Declarative workflow DAGs: list, show, save, delete, run, runs, ralph |
| `close automation [schedules\|goals\|team\|workflows\|webhooks] [--json]` | Consolidated overview of schedules, goals, team tasks, workflows and webhooks |
| `close webhook` | Webhook rules: create, edit, delete, test, trigger, notifications, read, list |
| `close serve` | Local TCP daemon (close-app-server protocol 1.2, `serve.db` queue, health endpoints) |
| `close sdk` | Stdio NDJSON JSON-RPC 2.0 host for the TS/Python SDKs |
| `close acp` | ACP agent over stdio |
| `close web` | Browser UI with host fence, trusted hosts and optional TLS |
| `close auth status\|set\|migrate\|retry` | Local credential references (`env:` / `keyring:` / `file:`); migrate plaintext keys into the keychain or retry keychain reads |
| `close services` | Service registry, plugin lifecycle states, profile layers, config HMR |
| `close office convert\|render\|recalculate` | Office document conversion / preview render / spreadsheet recalc (hidden maintenance command) |
| `close profile` | Inspect or reload profile / bundle / patch config (hidden) |
| `close hooks list` | List hooks loaded for a workspace (settings-json / hooks-json compatible hooks; hidden) |
| `close im` | Local IM bridge status/actions (hidden) |
| `close subagents` | External sub-agent adapters and status (hidden) |

## Output and exit codes

- `--json` prints machine-readable JSON for the commands that support it.
- Exit code 0 is success, 1 is a failed operation, 2 is a usage error
  (including a bare `close` without a TTY).
- Errors go to stderr; data goes to stdout.
