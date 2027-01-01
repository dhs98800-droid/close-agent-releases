# Close Agent 1.0.109 -- embedded workspace (incremental for this version)

> For architecture and security boundaries see `docs/WORKSPACE-1.0.108.md`;
> **For the protocol and client contract see `docs/WORKSPACE-PROTOCOL.md` (added in this version, must-read before changes)**.
> This document records only the changes of 1.0.109 relative to 1.0.108.

## 1. The bug fixed in this version

The call shape in `workspace.js` is `jsonFetch(apiUrl_("/api/..."))`, while `jsonFetch` internally goes through
`apiUrl_()` again. In a pure browser `API_BASE` is empty, so double prefixing is the identity; **in the desktop shell `API_BASE` is non-empty**,
so every request became `http://127.0.0.1:P` + `http://127.0.0.1:P/api/...`, which WebKit refused outright:

```
URL is not valid or contains user credentials.
```

Result: config / hello / stream / meta all failed inside the page -- the AI could not open the browser, and previews stayed blank forever.
The four `workspace_open` calls of 1.0.107 each timing out at the full 12.26 s were exactly this.

Fix: `apiUrl_()` returns inputs that are already absolute URLs unchanged.
Regression: real-machine step `absolute-api-base-is-not-double-prefixed` (actively forging the desktop-shell condition).

## 2. Request channel: from "broadcast" to "queue + claim"

| | 1.0.108 | 1.0.109 |
|---|---|---|
| Delivery | one SSE broadcast; if it is dropped, wait out the full budget | parked on the server; the panel **pulls** with `GET /api/workspace/stream` |
| Steady state | `setInterval` 1500 ms | long polling (the server holds for 1.2 s), no timer |
| Duplicate execution | both windows may execute | `claim` exclusive + `redeliver(1.5 s)` / `steal(6 s)` |
| SSE | is the delivery itself | **only a wake-up bell** (`CloseWorkspace.wake()`) |
| Failure | after 12 s one line "no answer" | <= 2.5 s, and states whether it is "not connected / heartbeat stopped / connected but not answering" |
| Refresh | state lost | `since=<cursor>` resumes; `truncated` is explicit |

## 3. The interface becomes a renderer

- `items[]` (`request / answered / expired / deferred`, sequence strictly increasing) -- **render only**.
- `pending[]` -- **execute only these**. The two must never be mixed (executing from the log = replaying historical clicks on every refresh).
- The cursor is stored in `localStorage["close.workspace.v1"].cursor`.
- Details and the seven-step client contract: `docs/WORKSPACE-PROTOCOL.md`.

## 4. Preview

- `api_meta` returns `url` **and** `url_error`; `url_for_path` errors out instead of returning an empty string when the content origin port is 0.
- An expired image handle (12 h / 512 LRU) is fetched once more automatically; on a second failure it reports "link expired".
- When an HTML artifact fails in the browser view, the error card gains one more action: "view source".

## 5. Two interactions

**Thinking block**: expanded as soon as it is created (height capped at `min(40vh,360px)`, internal scroll); when the turn ends an underdamped spring collapses it to one line
(`k=240 / c=18 / m=1`, zeta ~ 0.58, about 280 ms, one visible rebound); the original text is kept during the animation;
`prefers-reduced-motion` jumps directly.

**Inline file links**: `[name](close://open?path=/abs/path)` or `file:///abs/path` -> `.inline-file`,
**the href is removed**, leaving only `data-close-path`; click/Enter -> `CloseWorkspace.openPath()`.
Only absolute paths without `..` are accepted; `javascript:` / `data:` / a scheme hidden in the path / traversal paths are all refused.
The bottom delivery cards remain as the fallback.

## 6. Diagnosability

- `close-gui/src/logging.rs`: the desktop shell installs a file subscriber (previously **none was installed**),
  writing to `<data dir>/logs/close-app.log`, rotating at 8 MB.
- `POST /api/client-log`: page exceptions (including the failing URL and stack) are reported to the server log -- which is how this version located the direct cause of section 1.
- Authentication denials log one warn line; `hello` exposes `protocol / panel_owner / panel_beats / alive_ms`.

## 7. Changes in the test statement

`tests/ui/run_acceptance.sh` now uses an isolated data directory (`$OUTDIR/data`).
Previously it opened the real database and replayed the user's history into the page -- neither hygienic nor failure-free
(it once produced "the page already has 25 historical thinking blocks").
