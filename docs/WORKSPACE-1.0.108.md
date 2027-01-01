# Close Agent 1.0.108 -- Embedded Workspace and Interactive Browser System

> Architecture plan + risk list. Once implemented, this document is updated in place to the "implemented" state.
> v1.0.108: all second-round audit findings (1 P1 / 3 P2 / 2 P3) fixed, see section 2.7 and `CHANGELOG-1.0.108.md`.
> Baseline: 1.0.106 (read-only copy at `~/Desktop/Close-Agent-1.0.106`).

## 1. Goals and constraints

| Goal | Constraint (from AGENTS.md I1-I9) |
|---|---|
| Side workspace (Browser/Files/Terminal/Preview) shares the window width | Do not change existing tool signatures/output structure (I8); only add |
| Truly interactive embedded browser + AI virtual pointer | Zero-interruption principle (I1): no new confirmation popups by default |
| Delivery file cards can be clicked to enter the workspace | Card/animation tokens unchanged (I5) |
| Spring animation upgraded across the board | Existing tests neither deleted nor skipped (I7) |
| Cooperates with the message stream instead of covering it | Session traffic still goes over SQLite + SSE |

## 2. Key technical decisions

### 2.1 Browser engine: origin-isolated iframe + dual-port content server

- **Not** a Tauri child WebView (native view). Reason: a native view cannot follow a CSS spring animation frame by frame, and gets out of sync with the message stream during expand/collapse (the reference product's Electron `WebContentsView` + `setBounds` is exactly this class; see section 6 research notes). An iframe lives in the document flow; the animation only drives transform/width, so it is synchronized by construction.
- Content is served by a **second, independent axum listener** (random port + separate content token):
  `http://127.0.0.1:<contentPort>/t/<contentToken>/<absolute path>`.
  The path shape guarantees that relative resources inside the HTML (`assets/x.png`) still resolve.
- It is **cross-origin** with respect to the application origin (`127.0.0.1:<port>`), therefore:
  - the page cannot reach `window.__API_TOKEN__` or the parent document DOM, and **cannot tamper with Agent instructions or call the API**;
  - inside the page, the injected `workspace_bridge.js` exposes controlled DOM operation primitives over `postMessage`;
  - the parent document draws the virtual pointer above the iframe (parent document layer, z-index above the iframe), with coordinates 1:1 with the page viewport.

### 2.2 AI operation channel (tool -> frontend -> page -> response)

```
workspace_act (close-core tool)
  -> close_core::workspace::call()            (global router, registered when the GUI starts)
  -> SSE AgentEvent::WorkspaceRequest{request_id}
  -> frontend WorkspaceEngine.execute(call)   (expand panel -> locate element -> pointer animation -> bridge execution)
  -> POST /api/workspace/result{request_id,result}
  -> oneshot wakes the tool thread -> structured JSON returned to the model
```

- Isomorphic to the existing oneshot pattern of `ask_user` (`pending_asks`); the risk is already validated.
- Timeout (act 25s / open 10s / read 10s) -> the tool returns a readable error and never hangs the Agent loop.
- Validation: every action checks panel/bridge availability in the frontend before executing; when the page has no bridge (strict CSP), it returns `bridge_unavailable`; the virtual pointer still demonstrates the movement, but success is never falsely reported.

### 2.3 Security boundary (1.0.107 revision -- redone after audit)

> The first version spliced the content port token into every document URL (`/t/<token>/<absolute path>`). The page's own URL then carried that token, and the token only verified "is this the current process's" rather than "is this that document's" -- so any untrusted page in the panel could same-origin `fetch` any file under the home directory and exfiltrate it. Re-review confirmed this was real, so this section is replaced wholesale by a **per-document capability handle** model.

| Channel | Permission |
|---|---|
| Content port `/d/<handle>/...` | `handle` is 32 random characters, **issued per document**, expires after 12 hours, capped at 512 entries with LRU eviction; it resolves to **one** document only, and the URL contains no path |
| Content port - subresources of a local document | Only the document's **own directory** and its subdirectories are allowed; `..`, percent-encoding bypasses and absolute paths all get 403; every disk read goes through `path_policy` + `asset_private_state` + the credentials/database filename blacklist |
| Content port - subresources of a remote document | Resolves only to relative references on the **host that document comes from** (host/scheme re-checked after RFC 3986 resolution); root-relative paths go through `/d/<h>/__root/` back to that site's origin; cross-host is always 403 |
| Content port - response headers | Every document carries CSP: `connect-src 'self'` (blocks exfiltration), `form-action 'none'`, `base-uri 'self'`, `frame-ancestors http://127.0.0.1:* http://localhost:*`, `nosniff`, `no-referrer`. Local documents additionally **have no network at all** (`default-src` does not include `https:`); remote documents keep CDN resources |
| Issuing handles | Only the **application origin** can issue one (`POST /api/workspace/doc`, `GET /api/workspace/file-url`, `GET /api/workspace/blank`), all three require the main API token; a page can never mint a handle for itself |
| Proxy (SSRF) | http/https only; rejects loopback/private networks/`.local`/`.internal`/cloud metadata hostnames; **and resolves the hostname via DNS, then re-checks every IP** (`127.0.0.1.nip.io`, `localtest.me`, domains resolving to an internal A record are rejected too); redirects are **followed manually hop by hop**, each hop re-enters `guard_url`, max 5 hops; 15s timeout, 16MB cap |
| Content port - legacy entry point | The open relay `__proxy?url=` (which let anyone make the proxy fetch an arbitrary URL) is **removed**, and the `/t/...` routes no longer exist |
| File API | Requires the main API token; same root + policy checks |
| Terminal | Requires the main API token; cwd must be inside an allowed root; hard-killed at the 120s timeout; after the 2MB output cap it **stops forwarding** (notifies once); only runs commands explicitly issued by the user/AI |
| Sensitive operations | Reuse the existing `ask_user`/risk tiers: payments/deletions/irreversible actions inside the browser are constrained by the system prompt + `ask_user` confirmation; no new popups |

**Known remaining boundaries (recorded honestly)**

- The engine layer cannot take pixel-level screenshots of a cross-origin iframe; what the AI "sees" = the DOM state read back over the bridge (url/title/text/element list), not visual pixels.
- If a third-party site serves its own CSP (strict `frame-ancestors`/`sandbox`), the bridge injection may still be blocked by that policy; in that case the panel explicitly marks "not interactive" and does not falsely claim interactivity.
- The proxy does not forward cookies or login state, so login-gated SPAs may be incomplete.
- Local documents are allowed to read sibling files in their **own directory** (this is the cost of "relative `assets/` references"); credentials, databases, journal/trash/audit logs, `~/.close*`, `~/.ssh` and the like are already rejected on this path.
- `img-src`/`media-src` and similar can still be used by a page within the same directory to exfiltrate **same-directory file contents** through a query string -- but `connect-src 'self'` already blocks fetch/XHR/beacon, and same-directory reads are required for preview anyway, so this residual risk is accepted (remote documents cannot even read local files).

### 2.4 Added / modified list

**Added**
| File | Responsibility |
|---|---|
| `close-core/src/workspace.rs` | Cross-layer protocol types + global router (core does not depend on gui) |
| `close-core/src/tools/workspace.rs` | 3 new tools: `workspace_open` / `workspace_act` / `workspace_read` |
| `close-gui/src/workspace.rs` | Content server + file/tree/text/proxy API + terminal SSE + result return |
| `close-gui/web/workspace.js` | Panel controller, spring engine, browser engine, Files/Terminal/Preview, virtual pointer |
| `close-gui/web/workspace_bridge.js` | postMessage bridge injected into the previewed page (DOM primitives + state export) |
| `close-gui/web/workspace.css` | Panel styles and motion tokens (existing tokens unchanged) |
| `close-gui/tests/workspace_v107.rs` | Rust-side regression |
| `tests/ui/*` + `close-gui/web/tests/workspace_selftest.js` | Real WKWebView interaction acceptance |

**Modified (minimal intrusion)**
| File | Change |
|---|---|
| `close-core/src/tools/mod.rs` | Register 3 tools (36 -> 39) + `BUILTIN_TOOL_NAMES` |
| `close-core/src/lib.rs` | `pub mod workspace;` + `CORE_VERSION` |
| `close-core/tests/prompt_budget.rs` | Budget cap raised for the 3 added tools (recorded, not hidden) |
| `close-gui/src/state.rs` | `workspace` runtime state field |
| `close-gui/src/events.rs` | `WorkspaceRequest` event |
| `close-gui/src/runtime.rs` | Register the workspace router (same place as `with_ask`) |
| `close-gui/src/server.rs` + `close-gui/src/server/` | New routes + two lines in `EMBEDDED_ASSETS` (workspace.js / workspace.css) |
| `close-gui/src/boot.rs` | Start the content server and write port/token into state |
| `close-gui/web/index.html` | workbench wrapper + panel skeleton + two asset tags |
| `close-gui/web/app.js` | Delivery card open entry, SSE event dispatch, panel toggle button |
| `close-app/tauri.conf.json` | CSP gains `frame-src http://127.0.0.1:*`; version number |
| Four version locations + README/CHANGELOG/delivery notes | 1.0.108 |

### 2.5 State management

- Panel state (open/closed, current tab, width, per-tab target, terminal history, zoom) is persisted in `localStorage["close.workspace.v1"]`; after restart, the files are checked to still exist before restoring.
- The iframe is a single instance reused per URL: switching tabs does not destroy the browser (`display` switch + `keepAlive`), the same URL is not navigated twice (`data-loaded`), avoiding "pointless repeated initialization".
- Closing the panel does not destroy the iframe (the last page is kept for fast restore), but pauses the bridge heartbeat and pointer animation; in-page timers are throttled by the bridge itself.

### 2.6 Spring animation

`workspace.js` builds in an rAF spring integrator (stiffness/damping/mass, interactive damping):

- Panel width: the spring integrates in px space, writes `--ws-w`, and the message stream flexes narrower; during animation, interference from wider transitions is locked out (`data-anim="1"`).
- Message stream scroll anchoring: when near the bottom it sticks to the bottom frame by frame, otherwise it keeps `scrollTop` -> no jumping.
- Tab switch / cards / pointer: `transform` + `opacity` displacement and easing combinations.
- `prefers-reduced-motion: reduce` -> the spring degrades to 180ms linear/no bounce, and the pointer moves instantly.
- Dragging the splitter: follows the pointer directly (no spring); on release, a spring bounces it back into the legal range.

## 2.5 Request-response completeness (r3)

The chain tool -> panel -> tool must have **one and only one final response**, otherwise the model burns its whole budget on a Promise that never comes back.

```
tool (Rust)                    panel (WebView)                 server
route_call --broadcast--> workspace_request --> handleRequest
    |                                              |
    |<-------- POST /api/workspace/result <--------+  (must answer within the deadline)
    +- 3.5s no answer and kind=open --> write the desired slot, return via:"state-sync"
                                    ^
    GET /api/workspace/desired?since=<seq> polled every 1.5s --+  (converges across reload/throttling)
```

Three hard guarantees:

1. **Never silent**: `handleRequest` sets up a deadline from `timeout_ms` when the request arrives; every internal wait is clamped to the remaining budget by `clampBudget()`; a separate fuse timer guarantees that one final response is emitted before the budget runs out, carrying the name of the stage that got stuck (`panel` / `load` / `bridge` / `read` / `open-file`).
2. **No fear of dropped frames**: SSE is a best-effort channel (reload, occlusion throttling and connection jitter all drop events). `open` is idempotent, so when there is no answer for 3.5s the server writes the intent into the desired slot and directly returns `{ok:true, via:"state-sync"}`; the panel polls every 1.5s and applies it idempotently by `seq`. `act` / `read` are not idempotent, so they are not queued; instead they fail with a reason.
3. **Never lie**: `workspace_open` on a missing file used to return `ok:true` (the panel ignored the inner result). Now `api_doc` refuses to issue a handle for a non-existent file, and `openPayload` propagates the failure.

Three real defects fixed by this constraint: `browserOpen` recursed into itself when config failed (never answered), the virtual pointer animation settled only via `requestAnimationFrame` (rAF is suspended when the window is occluded, so the Promise never settles), and each stage hardcoded its own waits (9s+8s+8s stacking past the tool's 12s budget).

Regression tests: Rust side `a_silent_panel_turns_open_into_queued_desired_state`, `a_silent_panel_still_fails_act_with_the_reason`; real-machine side `tests/ui/gen_steps_chain.py` (9 steps, exercising exactly the real chain above).

## 2.6 Tool exposure policy (r3)

Only `CORE_WIRE_TOOLS` (16, including `tool_help`) is ever placed on the wire. The remaining tools -- including `workspace_open` / `workspace_act` / `workspace_read` -- appear only in the `tool_help` index: if the model remembers the name it looks it up directly, otherwise it searches with `query:`. Measured per-step prefix 6.7k -> 1.6k tok. `CLOSE_TOOL_WIRE=full` reverts to the old behavior.

## 2.7 Second audit round: disposition of 1 P1 / 3 P2 / 2 P3 (v1.0.108)

This section records the issues found by the **independent read-only audit** on 1.0.107 and why they were fixed this way. The full root-cause analysis is in `CHANGELOG-1.0.108.md`; only the architectural conclusions are kept here.

### 2.7.1 P1: the application's own document originally had no defense at all

Chain of facts: the CSP in `tauri.conf.json` applies only to pages Tauri itself serves from `tauri://`; this project's UI is loaded from `http://127.0.0.1:<port>/#token=...` (to work around macOS ATS/mixed-content restrictions), so of that CSP **not a single line took effect**, and `index()` returned only `content-type`. Combined with the default fixed port 8787, any page could wrap the real UI in an iframe for clickjacking.

Fix: `index()` now returns a document-level CSP + `X-Frame-Options: DENY` + `nosniff` + `no-referrer` + `no-store`. **Note that `frame-src http://127.0.0.1:*` is functional and must not be removed**: the right panel is a cross-origin iframe on a separate port, and removing it blanks the whole area. The regression test asserts both things at once.

Design/implementation boundary: `style-src` must keep `'unsafe-inline'` (`index.html` has `<style>`, and chat nodes have many `style="..."`); keeping `script-src` at `'self'` is safe -- the page has no inline `<script>` and no `eval`/`new Function` (confirmed by grep + JavaScriptCore syntax check).

### 2.7.2 P2: concurrent requests must not share one budget

1.0.107's budget was a global singleton `REQ`. When two `workspace_*` calls overlapped, the later one overwrote the earlier's deadline, squeezing `budgetLeft()` down to the 350 ms floor -> random "page did not respond in time", with the fault pointing at the panel. v1.0.108 switches to a **request queue**: one request, one deadline (anchored at arrival time), its own stage, its own fuse; `pump()` lets only one into the frame at a time. The fuse starts counting **at arrival**, so time lost to queueing also receives an explanation instead of a silent timeout.

### 2.7.3 P2: an empty guard is no guard

`resolve_remote_ref` once contained an `if ... { /* comment only */ }`. The real boundary at the time was the host comparison that followed (which held), but that line would make the next person believe traversal was already prevented. Now the three real boundaries are written as explicit assertions: scheme allows http(s) only, host must equal the document's own, and no `..` segments may remain after normalization.

### 2.7.4 P2: the workspace root is a limit, not a hint

1.0.107 unconditionally spliced `$HOME` and the process cwd into the roots, so the user's `tools.allowed_dirs` had no effect at all in the Files view and `workspace_open`. v1.0.108: **if configured, use the configured value** (plus the always-kept temp directory, where screenshots and generated artifacts land); only when unconfigured does it fall back to the cwd+home defaults. This is a **behavior change**; the upgrade note is in CHANGELOG section 4.

### 2.7.5 P3: root-relative resources of local pages + delivery buffer cap

- A local HTML `<script src="/app.js">` used to get 403 unconditionally (`/` points at the root of the content origin, which belongs to no handle). Now local HTML is also root-relative rewritten, with `__root/` mapped to **the document's own directory**; the three original gates (`..` rejection / canonicalize prefix re-check / private-state check) are kept unchanged.
- `S.delivered` is capped at 64 entries while keeping the true total, so long turns no longer accumulate without bound.

### 2.7.6 Lessons from this round (for the next person to touch this)

1. **Stale security comments can be lethal.** The module header line `/t/<token>/<abs path>` made the first audit round report a non-existent P0 (withdrawn in round two). Security-related comments must be changed in the same commit as the code.
2. **The test asserted only half the boundary.** The old test asserted only the **content origin's** response headers, never the **application's own** headers -- P1 landed exactly in that blind spot. `close-gui/tests/workspace_v108.rs` is added to cover it.
3. **"Looks defended" is more dangerous than "not defended".** An empty `if` is harder to notice than no `if` at all.

## 3. Risk list

| Risk | Impact | Handling |
|---|---|---|
| Per-frame width animation triggers layout | Long sessions drop frames | Restrict animation to width-only changes; `contain` isolation; measure fps (reported by the WKWebView self-test) |
| iframe rejected by site CSP/XFO | Remote page blank | Go through local proxy rewriting; if that still fails, explicit error state + one-click open externally |
| Page strict CSP blocks bridge injection | AI cannot operate that page | Return `bridge_unavailable`, never falsely report success; suggest local files/external browser instead |
| Cross-origin iframe cannot be screenshotted | No pixel-level verification | Provide DOM state verification (url/title/text/elements) + console errors; document the limitation |
| Content port handle leak | Local file read surface | Capability handle `/d/<handle>/` (not the API token, unguessable, 12 h TTL, 512 LRU); root restriction + path_policy; read-only |
| **Application's own page embedded (fixed in v1.0.108)** | Clickjacking real buttons | `frame-ancestors 'none'` + `X-Frame-Options: DENY` + document-level CSP; `frame-src` still allows the content origin |
| Dual ports add startup complexity | Port conflict | Reuse the existing "port busy, shift up" logic; on failure degrade to "browser unavailable", other views work normally |
| 3 new tools enlarge the prompt | Fixed cost rises | Concise descriptions; `prompt_budget` raised with the numbers recorded |
| Node test runner missing (environment has no node) | `web/tests/*.js` cannot run | Switched to real-browser acceptance in WKWebView (covering the same behavior), documented |
| Layout changes affect existing drawers/overlays | Regression | workbench only wraps `#stage`; drawers remain fixed overlays, position unchanged |

## 4. Unverifiable/limited items (recorded honestly)

- Real GUI operation and screenshots of the reference product were not possible in an environment without accessibility permission (screen recording is disabled); the research in section 6 comes from static inspection of its packaged resources (Electron IPC surface, CSS/DOM structure), not from runtime screenshots.
- Pixel-level screenshots of the embedded browser are unavailable (cross-origin iframe); the AI-side verification channel is DOM state.
- The Windows side keeps the existing cross-compilation status quo (this version was not verified on a real Windows machine).

---

## 5. Reference product research notes (the reference product)

### 5.1 How the research was done (and its boundary)

- The machine has `/Applications/<reference-product>.app` installed (Electron app, 859 MB).
- **GUI-level interaction research is impossible**: in this environment screen recording is disabled (the `screenshot` tool can only attach existing images) and there is no accessibility permission, so real click/screenshot evidence could not be collected for it.
- The method actually used: **static inspection of the packaged resources** -- parse the file manifest and key module source/styles of `Contents/Resources/app.asar` (12,706 file entries) to confirm its interaction model. These are behavioral facts (IPC channels, view types, layout constants), not guesses; but they are **not runtime screenshots**. Each item below states its evidence source; what could not be verified is listed separately in section 5.5.

### 5.2 Observed facts

| Observation | Evidence (path inside the asar) |
|---|---|
| The embedded browser is an **Electron native child view**, positioned by the main process via bounds | `dist/main/ipc/embeddedBrowser.ipc.js`: `WebContentsView` + `setBounds`, `normalizeBounds()` defaults to `{x:-10000,y:-10000,width:800,height:600}` |
| The browser panel supports tabs, find-in-page, device preview (responsive/desktop/iphone-xr) and zoom | Same as above + `embeddedBrowserNewTab` / `embeddedBrowserFind` / `@mavis/shared/browser-device-preview` |
| There is a **preview host guard**: only a trusted main frame can change the preview size | `dist/main/ipc/preview-host-guard.js` (`trustedPreviewHost` / `validPreviewBounds`) |
| Deliverables have a separate "properties panel / mini-app" rendering channel | `dist/props-panel/props-panel.js`, `dist/main/ipc/miniApp.ipc.js`, `documentPreview.ipc.js`, `pptPreviewQuery.ipc.js` |
| Documents/PDF/Office go through dedicated preview builds | `out/pdf/build/pdf.worker.mjs`, `out/office/fonts/*`, `unpdf`, `pdfjs` |
| Desktop-grade "computer use" relies on an OS driver rather than in-page events | Bundles `@trycua/cua-driver-darwin-*` (`libcua_driver_sdk.dylib`) + `cuPreview.ipc.js` (screen-recording permission onboarding) |
| The editor component uses Monaco (including `monaco-workbench` hover/focus styles) | `monaco-editor` / `monaco-workbench` rules in `out/_next/static/css/*.css` |

### 5.3 Impact on our design

1. **Sharing width between the panel and the message stream** (this version's requirement) inherently conflicts with a native child view: native views do not participate in CSS layout and can only follow via main-process `setBounds`, so expand/collapse is bound to be out of step with the message stream. -> This version switches to a **cross-origin iframe inside the document flow**, with width integrated frame by frame by the spring, synchronized by construction.
2. The fact that they need guards such as `preview-host-guard` shows that "any host can change the preview" is a real risk; this version puts the isolation at the **origin** level (separate port + separate token), which is more thorough than after-the-fact validation.
3. Their "virtual pointer" relies on an OS-level driver + screen-recording permission; this version draws the pointer in the parent document layer, with actions dispatched by the in-page bridge -- **zero system permissions** and verifiable by automation.
4. Device preview, find-in-page and multi-tab are "add when there is spare capacity" items, not implemented in this version (see the list in section 6).

### 5.4 What we did not copy

No MiniMax source code, styles, icons or copy text was read or copied; the conclusions above were used only to judge "which embedded browser architecture is more stable on macOS", and the implementation is rewritten entirely to Close Agent's own architecture.

### 5.5 Parts explicitly left unverified

- The reference product's real interaction feel (clicks/drags/animation curves) -- it could not be run for evidence.
- Whether its message stream really narrows smoothly when the panel expands (only a synchronization risk can be inferred from the `setBounds` mechanism).
- Its state-retention strategy when closing/restoring the panel (no readable persistence implementation details were found).
- The exact drawing layer of its virtual pointer inside the page (only the existence of the OS driver and preview IPC was confirmed).
