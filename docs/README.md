# docs/ — Project Documentation Index

> Up one level: `../AGENT_ATLAS.md` · Engineering rules: `../CONTRIBUTING.md`

| Document | Contents |
|---|---|
| `ARCHITECTURE.md` | Layers, crate responsibilities, tool registry, invariants and version sync |
| `USER_MANUAL.md` | User manual for CLI, GUI and desktop app |
| `CAPABILITY-MATRIX.md` | Local capability coverage and known gaps |
| `CHANGELOG-5.3.0.md` | 5.3.0 release record: four merged lines - simplified prompt charters with paper basis and pure ASCII model-visible text, cross-model conversation continuity and full status-bar sync, persisted sandbox tier and two-form task list with one-key Atelier stop, formula-driven Atelier GUI redesign with mission stop/pause/resume, polished terminal front end and CLI/TUI-GUI parity |
| `CHANGELOG-5.2.2.md` | 5.2.2 release record: opening the model edit sheet no longer flashes the Model name field (legacy form-flash highlight removed) |
| `CHANGELOG-5.2.1.md` | 5.2.1 release record: saved model rename and stable selection highlight in the model sheet, per-profile context window isolation in the CLI terminal, folded model plans, two brief charter principles (interface contracts; keep checks honest) |
| `CHANGELOG-5.2.0.md` | 5.2.0 release record: dual-charter prompts (normal loop and Atelier roles), forced-verification gates and plan-ledger evidence gates retired, four-element tool contracts and cross-wire tool parity |
| `CHANGELOG-5.1.1.md` | 5.1.1 release record: organization renamed to NullVektor with a collision notice, Atelier promoted to the formal local autonomy/orchestration mode and the legacy Close mode retired from the GUI, prompt/CLI/docs sync, regression fixes |
| `CHANGELOG-5.1.0.md` | 5.1.0 release record: TUI true-order transcript + Ctrl+C commit-once fix, Atelier P1-P5 (contracts and views, parallel leases, deeper prove, distill/safety/offline, mission view) |
| `CHANGELOG-5.0.0.md` | 5.0.0 release record: independent CLI Close mode, Close out of Beta, Atelier local Super Agent P0 slice, live folded summaries, model narration, thinking-stream fade fix, all-platform updates |
| `CLI-GUI-PARITY-5.1.1.md` | Atelier CLI/GUI parity matrix and verification (5.1.1) |
| `ATELIER.md` | Atelier paradigm: contracts, ledger, Forge/Prove/Land loop, recovery, `close super` entry and roadmap |
| `CHANGELOG-4.5.0.md` | 4.5.0 release record: truthful image bridge, visible wrong-tool guidance, prompt slimming and tool descriptions |
| `CHANGELOG-4.4.0.md` | 4.4.0 release record: model-visible prompt relaxation (≥40% shorter), unified release/update configuration (dhs98800-droid/close-agent-releases), latest thinking-effort dialects for major vendors, workspace-wide version bump and personal-path cleanup |
| `CHANGELOG-4.3.1.md` | 4.3.1 release record: CLI TUI fixes - thinking blocks follow each tool call in arrival order (live, `close ask` text output and session replay), tool row/payload ellipsis adapts to the live terminal width and resize on every platform |
| `CHANGELOG-4.3.0.md` | 4.3.0 release record: GUI approval binds the real tool call, Close unified pause and openable task table, CLI/GUI thinking display and Markdown rendering, CLI hides GUI-only visualization tools, documentation cleanup and NullVektor copyright |
| `CHANGELOG-4.2.2.md` | 4.2.2 release record: cross-platform file drag-and-drop - native Tauri drop paths on Windows/macOS/Linux, folders/Unicode/Windows paths, HTML5 browser fallback, DMG delivery (no DMG ZIP) |
| `CHANGELOG-4.2.1.md` | 4.2.1 release record: credential-slot fix - a newly saved key is no longer overwritten by a stale legacy key slot; GUI/CLI mirroring and cache consistency-recovery and status fixes, DMG+ZIP delivery |
| `CHANGELOG-4.2.0.md` | 4.2.0 release record: CLI/GUI settings and command-surface parity, Close (Beta) polish, screenshot-tool residual notes |
| `CHANGELOG-4.1.1.md` | 4.1.1 release record: CLI split-import compile fix (non-Unix cfg), neutral third-party naming cleanup across the source tree, docs/gates alignment |
| `CHANGELOG-4.1.0.md` | 4.1.0 release record: close-core mega-file split into modules (max source file under 10,000 lines) and smart skill routing (bilingual triggers, hint/auto/off, one skip nudge, CLI/GUI visibility) |
| `CHANGELOG-4.0.4.md` | 4.0.4 release record: CLI/GUI map max_tokens, temperature and every Config runtime field through one shared mapper |
| `CHANGELOG-4.0.3.md` | 4.0.3 release record: CLI honors `[tools] max_turn_secs` (0 = no deadline) and reports failed turns as failures |
| `CHANGELOG-4.0.2.md` | 4.0.2 release record: video/audio multimodal input + read_media, Close-mode jitter fix, todo-zero CLI/document pass |
| `CHANGELOG-4.0.1.md` | 4.0.1 release record: model-surface English + UI polish release |
| `CHANGELOG-4.0.0.md` | 4.0.0 release record: integration candidate (10 reference-parity branches merged) |
| `CI.md` | CI workflow matrix and cross-platform build process: what each workflow does, whether it blocks, and the single-build-entry / pin-gate rules |
| `RELEASE-FORMAT.md` | Release naming, manifest rules and order |
| `release-format.toml` | Machine-readable release configuration |
| `subsystems/README.md` | Subsystem documentation index |
| `cli/README.md` | CLI command reference and TUI guide |
| `i18n/README.md` | Documentation localization rules and checker |
| `MEMORY.md` | Long-term memory tools and local storage |
| `SKILLS.md` | Skill pack format and CLI |
| `DEPENDENCIES.md` | Dependency and data boundaries |
| `PLATFORM-PORTS.md` | Platform boundaries |

Public source packages ship English documentation only. Runtime UI localization resources remain under `close-gui/web/` and are not documentation.

Legacy 1.x–3.x `CHANGELOG-*.md` files sit at the repository root of the development tree; they are dated release history, are not rewritten, and are not shipped in the neutral source package.
