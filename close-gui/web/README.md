# close-gui/web -- Chat interface (frontend, owns "what the user sees and operates")

Pure HTML / CSS / JS, **no build step, no framework, no npm**; the whole bundle is compiled into
the `close-gui` binary via `include_str!`, so changing anything here requires rebuilding Rust.

> Parent guide: `../../AGENT_ATLAS.md`  Per-file responsibilities: `../../AGENT_ATLAS.md` section 6.2

## Main program: five slices, fixed order

The client main program was split from a single `app.js` into five slices, loaded in order by `index.html`, and
pinned by `close-gui/tests/v300_frontend_split.rs` (each slice <=4000 lines, order unchanged, total concatenated size not reduced):

| File | Content |
|---|---|
| `app-core.js` | Slice 1: state, SSE connection, shared helpers |
| `app-chat.js` | Slice 2: message rendering, Markdown, reasoning blocks |
| `app-tools.js` | Slice 3: tool cards, tool rows, diff |
| `app-sessions.js` | Slice 4: session list, switching, search |
| `app-shell.js` | Slice 5: shell, settings panel, startup |

The old single `app.js` has been split into five slices; locate code by function name rather than relying on old line numbers.

## Other files

| File | Content |
|---|---|
| `index.html` | Single-page skeleton + script load order (the order is tested) |
| `style.css` | All styles (including motion tokens, `.ref-think` reasoning block line wrapping) |
| `tool_card.js` / `tool_text.js` | Tool card builder / tool row copy shared by live and replay |
| `todo-panel.js` | Todo panel (the UI for `todo_write`) |
| `subagent_group.js` | Grouped display for subagents (`spawn_agent`) |
| `error_list.js` / `chart-block.js` | Error list / inline chart |
| `workspace.js` / `workspace_bridge.js` / `workspace.css` | Workspace panel, in-page postMessage bridge, panel styles |
| `ws-tabs.js` / `workbench.js` / `review.js` / `side-chat.js` / `canvas.js` | Tab geometry / workbench / review / side chat / canvas |
| `sidebar-ia.js` / `close-rail.js` / `squircle.js` / `image-settings.js` / `boot-guard.js` | Sidebar / Close rail / rounded corners / image settings / startup watchdog |
| `services-panel.js` | v3.2 Settings -> Services: service registry, plugin lifecycle, Profile layering and HMR state, plugin row toggles (`GET /api/services`, `POST /api/services/plugin/toggle`, `POST /api/profile/reload`) |
| `marked.min.js` / `hljs.*` / `katex.*` | Bundled Markdown, syntax highlighting, TeX (vendored, do not modify) |
| `icons.svg` | Icon sprite |
| `tests/` | Frontend tests (Node and real browser) |

## No-go zones

- Card / motion tokens and the tool card enter animation **must not change** (hard constraint I5).
- User-visible strings must come from the `en` catalogue (`lang/en.json`).
- Static assets need no API token; any call to `/api/*` must carry `window.__API_TOKEN__`.
- When adding any script or style: update `index.html`, `EMBEDDED_ASSETS` in `close-gui/src/server.rs` and
  `close-gui/tests/v105_static_assets.rs` together, otherwise the browser gets 401/404.

## Verify

```bash
cargo test -p close-gui        # frontend contract tests live in close-gui/tests
```
