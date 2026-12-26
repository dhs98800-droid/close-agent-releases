# Close Agent 4.5.0

4.5.0 focuses on four things: truthful image/vision bridging, global actionable wrong-tool guidance, another round of prompt slimming, and a complete tool-description audit. It also bumps every version surface to 4.5.0 and makes the public source archive English-only and vendor-name-free.

## 1. Truthful image reading and vision bridge

### Root cause in 4.4.0
- `read_file` refused raster images with `binary file not supported by read_file; use screenshot/vision path instead` (a dead-end hint that named GUI-only tools hidden in CLI runs).
- The agent loop then replaced the whole tool result with one boilerplate line: `the image has been attached ... you can SEE it directly. Do not call read_file ...`. That claimed visibility even when vision was disabled, the file could not be read or the per-turn cap was full, while deleting all citable metadata (name, path, MIME, size, dimensions).
- Models doubted what was in context and diverted to numeric pixel checks or layout scripts instead of using the image.

### Fix
- `read_file` now treats raster images (PNG/JPEG/GIF/WebP/BMP/AVIF, classified by magic bytes, not extension) as first-class reads: it returns metadata (`media_kind: image`, `media_path`, `media_mime`, `size_bytes`, `image_width/height`) instead of an error. `binary=true` remains the explicit base64 path and skips attachment.
- The agent bridge (`close-core/src/agent/media.rs`) reports per-image outcomes truthfully:
  - attached: `[image attached]`, attachment ordinal (`attachment #N`), file name, path, MIME, dimensions and byte size; the bytes are queued in `ChatRequest.vision` (existing wire tests prove the request carries `image_url` content parts);
  - not attached: `[image NOT attached]` with the concrete reason (vision disabled for this model, per-turn cap of 16, unreadable/invalid/policy/size) and a visible next step (`run_shell` for metadata, or ask the user to enable vision);
  - mixed batches report both attached and not-attached entries; `show_image` still carries its paste lines exactly once.
- `ChatRequest.vision` is verified end-to-end by `close-core/tests/v450_vision_guidance.rs` (scripted provider captures the real follow-up request): attached bytes present, metadata in the tool message, vision-disabled sends no image and says so, 3-image batch attaches all 3, 17 images attach 16 and report exactly one NOT attached, `binary=true` returns base64 without hijacking.
- `read_file` description, `show_image` and `screenshot` descriptions now state what they actually do and which tool to use to inspect an image; CLI-hidden tools are never recommended in CLI mode.

## 2. Global actionable wrong-tool guidance

- New `close-core/src/tool_guidance.rs` holds one alternative-tool table (60+ mappings covering reading, media, editing, searching, terminal/jobs, documents, automation/team/goal, todo/skills/advisor/delegation, workspace/panel/close helpers, MCP forwarding and unknown tools).
- `ToolRegistry` appends `[guidance] ...` to failed calls from every built-in, host and MCP tool at one exit point. Candidates are filtered by the current visibility rules: `tool_surface::hidden_now` (CLI hides GUI-only visualization/panel tools), exposed-surface membership and capability-gated `read_media` (only when the active model declares audio/video input). A CLI failure never recommends `workspace_read`, `screenshot`, `show_image` or an unlisted `read_media`.
- Tool-level errors were also fixed at the source: directory/file mix-ups in `read_file`/`list_dir`, audio/video guidance from `read_file`, non-media guidance from `read_media`, capture-disabled guidance from `screenshot`, unknown-tool errors pointing to `tool_help`, and MCP tool failures naming `tool_help` plus the server.
- Tests: `v450_vision_guidance.rs` covers read_file on directory, list_dir on a file, read_file on audio, read_media on text, unknown tool, hidden GUI-only tool and asserts no alternative target is CLI-hidden; module self-tests assert every table target is a real tool and hidden tools are filtered.

## 3. Prompt slimming (measured, isolated environment, no third-party skills)

Measured through `build_system_prompt_for_wire` on an empty workspace with the full 61-tool index (token estimate = chars / 3.5):

| Wire | 4.4.0 chars | 4.5.0 chars | Change | 4.4.0 ~tokens | 4.5.0 ~tokens |
|---|---:|---:|---:|---:|---:|
| chat-completions wire | 11,237 | 8,899 | **-20.81%** | 3,211 | 2,543 |
| native-messages wire | 11,309 | 8,923 | **-21.10%** | 3,231 | 2,549 |
| local | 11,205 | 8,903 | **-20.54%** | 3,201 | 2,544 |

- Tool index: 4,382 -> 3,486 chars (-20.4%); `manual.md` template: 707 -> 421 chars; three wire contract files: 5,167 -> 4,621 chars (each still >=1,500 chars with the same seven ordered sections); shared prompt blocks reduced while keeping every contract assertion.
- Compared with 4.3.1 (18,909 / 18,931 / 18,716 chars), total assembled prompt reduction is about 53%.
- All model-visible assets remain English (`model_surface_english` 7/7). Safety and approval invariants, the nine-class HIGH-RISK table, termination grammar, `tool_help` contract and every exposed tool row are preserved. No assertion was relaxed and no test was deleted.
- Snapshot hashes re-recorded for v4.5.0 (chat-completions / native-messages / local wire): `0xb8e4861b9c1cdb67` / `0x79f34bcd770e0e7f` / `0x6d76454895a99b3b` (the comment records the previous 4.4.0 values and the named causes).

### Design basis (public research, real sources)
- Yao et al., *ReAct: Synergizing Reasoning and Acting in Language Models* (2022), https://arxiv.org/abs/2210.03629 — interleaving short reasoning with tool observations works better than offline planning; keep one concise loop statement, not stacked rules.
- Liu et al., *Lost in the Middle: How Language Models Use Long Contexts* (2023), https://arxiv.org/abs/2307.03172 — ordering and length matter; move detail behind `tool_help`, keep the always-on prompt short and put project notes last.
- Zhou et al., *Instruction-Following Evaluation for Large Language Models* (2023), https://arxiv.org/abs/2311.07911 — compact, verifiable instructions are easier to follow than verbose rule lists; keep checkable bullets and remove motivational prose.
- Shinn et al., *Reflexion: Language Agents with Verbal Reinforcement Learning* (2023), https://arxiv.org/abs/2303.11366 and Chen et al., *Teaching Large Language Models to Self-Debug* (2023), https://arxiv.org/abs/2304.05128 — concrete error feedback helps recovery; error messages must state the observed failure and a next action, which motivates the visible `[guidance]` line.
- Yang et al., *SWE-agent: Agent-Computer Interfaces Enable Automated Software Engineering* (2024), https://arxiv.org/abs/2405.15793 — compact, predictable tool interfaces and informative errors change model behavior; motivates crisp one-line tool purposes plus on-demand schemas.
- Patil et al., *Gorilla: Large Language Model Connected with Massive APIs* (2023), https://arxiv.org/abs/2305.15334 — retrieval/selection accuracy depends on accurate API documentation; motivates the description audit and `tool_help` consistency.
- *The Prompt Report: A Systematic Survey of Prompting Techniques* (2024), https://arxiv.org/abs/2406.06608 — survey evidence that structured context, clear task statement and concise instructions outperform long prescriptive prompts.

The 40% additional-reduction target was not fully reached because `v110_prompt_pack.rs` keeps a fixed >=1,500-char minimum per contract, the nine-class high-risk table is 846 chars and the termination/approval/tool contracts are mandatory; further cuts would require relaxing those safety assertions, which was deliberately not done.

## 4. Tool description audit

- All 84 built-in descriptions and parameter descriptions are English (`model_surface_english`: 7/7), complete first sentences, and every exposed tool's first sentence is <=96 chars with an action verb (verified by `tool_docs` tests).
- Host/CLI/GUI tool descriptions remain aligned with `tool_help`; unknown names return capability candidates; MCP fallback descriptions now say `MCP tool '<raw>' from server '<server>'; call tool_help on '<name>' for its schema.`
- Fixed descriptions that contradicted behavior or named hidden tools: `read_file` (image attach semantics, audio/video guidance), `read_media` (truthful attachment outcome, neutral wire wording), `show_image` (layout-only for the user; use `read_file` to inspect), `screenshot` (attach-only, no capture), `use_skill` (BEFORE planning/ACTING + AVAILABLE SKILLS preserved).
- `close-gui/tests/prompt_budget.rs` and `close-core/tests/prompt_budget.rs` ceilings unchanged; tool tables/indices/help are generated from the live registry and stay in sync.

## 5. Version and source hygiene

- Version 4.5.0 synced across workspace `Cargo.toml` files, `Cargo.lock`, `CORE_VERSION`, `close-app/tauri.conf.json`, `build/runtime-manifest.toml`, all `build/runtime-lock/*.json`, `COMMIT.txt`, `AGENT_ATLAS.md`, `docs/ARCHITECTURE.md`, SDK manifests and docs; release repository stays `dhs98800-droid/close-agent-releases`.
- `AGENT_ATLAS.md` rewritten in English with the same structural contract (`scripts/map-check.py`: 24 top-level dirs, 13 crates, 84 tools, 0 missing paths).
- Public source archive `scripts/package-source.sh` now prunes non-English and vendor-named public documents (keeping required English entry docs), and `scripts/verify-source-package.py` fails on any CJK or vendor/competitor name in a packaged `.md` document. Runtime UI localization resources under `close-gui/web/` are not documentation and are untouched.
- No cloud accounts, cloud sync or platform-only dependencies were added; the source tree stays platform-neutral and local-first. Delivery/installation details and test logs are recorded in the delivery folder.
