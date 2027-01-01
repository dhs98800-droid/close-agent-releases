# CLI vs GUI settings/command parity list (4.2.0)

This list compares, item by item, the GUI settings panel (the 9 sections of `close-gui/web/index.html` and
the `/api/*` routes of `close-gui/src/server/*.rs`) with the CLI's existing commands/subcommands/arguments,
recording which already exist, which were completed this time, which had inconsistent semantics fixed, and which items still need the GUI and why.
Regression test: `close-cli/tests/v420_cli_gui_parity.rs`.

## 1. Settings read/write (`close settings show` / `close settings set`)

| GUI setting (section) | GUI field/API | CLI (4.2.0) | Status |
|---|---|---|---|
| General - Theme | `theme` light/dark/auto | `settings set theme light\|dark\|auto\|cli` | Exists; added dark/auto (4.1.1 only accepted light/cli, semantics inconsistent) |
| General - Max output | `max_tokens` 1024-131072 | `settings set max-tokens` | Exists, same range validation |
| General - Workspace | `workspace` (existing directory, not root, not restricted) | `settings show workspace` / `set workspace <dir\|none>` | New, reuses `path_policy` validation |
| General - Subagent concurrency | `cap_cloud` / `cap_local` (empty/0=inf) | `settings set cap-cloud\|cap-local <n\|auto\|unlimited>` | New; also fixes the core defect where a cleared field (None) was merged back from the old key in `config.toml` |
| General - Python | `python_path` | `settings set python-path <path\|auto\|none>` | New; clearing to auto now really writes back |
| General - Max steps | `max_steps` (0=unlimited) | `settings set max-steps <n>` (0=default) | Exists; changed to 0=unlimited same as the GUI (the old implementation wrote Some(0)) |
| General - Search | `search_endpoint/provider/key/url/endpoints` | `settings set search-endpoint\|search-provider\|search-key\|search-url\|search-endpoints` | New; search-key only echoes a mask and refuses masked writes |
| General - Sounds / todo floating button | `sounds_enabled` / `todo_fab_enabled` | `settings set sounds\|todo-fab on\|off` | Exists |
| General - Auto-update | `update.enabled/interval/source/pubkey` | `settings set auto-update\|update-check-hours\|update-source\|update-pubkey` | Exists (reuses `update::apply_setting`) |
| Model | `base_url/api_key/model/wire_api` | `settings set base-url\|api-key\|model\|wire` | New base-url/api-key; model/base-url/wire sync the active profile (same as saving in the GUI; the old CLI changing model would clear active_profile) |
| Model - Capability switches | `vision/video/audio` | `settings set vision\|video\|audio on\|off` | Exists (introduced in 4.0.2) |
| Model - Thinking | active profile `reasoning/effort` | `settings set thinking\|effort` | Exists |
| Model - Context | `context_window` | `settings show context` / `set context <tokens>` | Exists; show changed to echo the effective value (consistent with GUI `SettingsView.context_window`) |
| Security - Sandbox | `sandbox` read-only/workspace/danger | `settings set sandbox` | Exists; added `apply_sandbox_runtime` |
| Security - Approval tier | `intercept` auto/smart/block/off | `settings set intercept auto\|smart\|block\|off` | Exists; added `auto` (the old CLI rejected a value the GUI could write); show displays auto |
| Security - Approval policy/timeout | `approval_policy` / `approval_timeout_secs` | `settings set approval-policy ask\|never` / `approval-timeout` | approval-policy new; the timeout key also accepts the `600s` form |
| Security - Risk judge | `judge_enabled` / `judge_timeout_ms` | `settings set judge-enabled on\|off` / `judge-timeout-ms <ms>` | New (0=default 2000, max 60000, no truncation) |
| Security - Per-turn time limit | `max_turn_secs` | `settings set max-turn-secs` | Exists |
| Security - Autonomy level / trust mode | `autonomy_level` / `trust_mode` | `settings set autonomy cautious\|balanced\|full` / `trust-mode on\|off` | New |
| Security - Confirmation countdown | `confirm_timeout_secs` | `settings set confirm-timeout <n>s` | New |
| Security - Outbound network | `net_mode` / `net_allow` | `settings set net-mode off\|log\|strict` / `net-allow <hosts>` | New, and immediately `install_net_policy` |
| Security - Permission presets / project trust | `/api/permissions/*` `/api/project/trust` | `close permission show\|catalog\|use` / `close trust list\|show\|set\|clear` | Exists |
| Security - Security check allowlist | `allowlist` | `close allowlist [list\|add\|remove]` | Exists |
| Advisor | `/api/advisor` | `close advisor status\|ask\|use\|on\|off` | Exists |

## 2. Model management (GUI model page -> `close models`)

| GUI operation | CLI (4.2.0) | Status |
|---|---|---|
| List models and the current active one | `models list` | Exists |
| Discover available models | `models discover` | Exists |
| Add a model (endpoint/model/wire/context/capability switches/activate) | `models add` | Exists |
| Edit an existing model (change endpoint, model, wire, context, vision/video/audio switches) | `models edit <name> [--vendor ... --base-url ... --model ... --api-key ... --wire ... --context ... --vision on\|off --video ... --audio ... --activate]` | **New**; the active profile syncs `[model]` |
| Switch/delete | `models use` / `models remove` | Exists |

## 3. Settings panel operations that used to be GUI-only (completed this time)

| GUI section/route | CLI (4.2.0) | Notes |
|---|---|---|
| Model page - custom vendor presets `/api/vendors` | `close vendor list\|set\|delete` | Same validation as the GUI (`VendorPreset::normalized` + `validate_catalog`); on delete, pins the dialect of affected profiles |
| Settings - Image generation `/api/image`, `/api/image/test` | `close image show\|set\|test` | Writes only `[image]`; the key only echoes has_key; test reuses `generate_image::probe` |
| Security - Permission rules `/api/permission/rules` | `close permission rules list\|set --allow ... --deny ... [--json]` | Shares validation/read-write with the GUI through `close-core` (`permission-rules.json`); whole-table replacement semantics identical |
| Security - Recent egress `/api/net/egress` | `close net status\|egress` | Reads the same `[net]` config and the in-process egress ring |
| Tools page - Persisted tools `/api/tools` | `close tools stored` / `close tools delete <name\|path>` | Only allows deleting files inside the tools directory; quota 125 same as the GUI |
| Security - Keychain `/api/settings/keyring*` | `close auth status\|migrate\|retry` | status adds state/key_slots/persistent; migrate reuses `secrets::migrate_config_file`; the memory store is explicitly refused |
| Update chip `/api/update/status\|download\|cancel` | `close update status\|download\|cancel` | Goes through the same-named routes of the running app |
| Close (Beta) sessions and items | `close --new`, `close --status` (including task results), `close item status <id> <status>`, `close item cancel <id> <session>`, `close item show` (including task results) | Calls the same routes or the same SQLite tables as the GUI rail/sidebar |
| Session cancel | `close session cancel <id>` | Calls `POST /api/sessions/{id}/cancel` |

## 4. Routes that still need the GUI (or are window state), and why

The `GUI_ONLY` table in `close-cli/tests/v300_cli_parity.rs` keeps these routes and their reasons:
event stream, window layout (workbench/canvas/sidechat), browser resources and one-time asset tokens,
drag-and-drop upload, first-run wizard local probing/connection test/directory picker, in-window approval/ask responses, cancelling the current window's
turn, hardware/platform display, sound resources, tokenizer counting, difficulty estimation, task card/session activity state,
workbench tabs. They are all window/in-process state, or the data is already covered by existing CLI commands
(such as `/api/preimage` covered by `close changes --json` + `undo`).
Charts/canvas and folder grouping are GUI interaction forms; the CLI covers the data surface with flat lists and JSON output.
