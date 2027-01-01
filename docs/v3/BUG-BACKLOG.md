# Known issues list (BUG BACKLOG)

Updated 2026-12-13 (after the v3.0.5 clearing); 2026-12-17 4.0.2 review: no new unhandled P0/P1/P2.
**Record here only, do not fix**; when enough have accumulated, process them in batches.
Rule: P0/P1 jump the queue at any time; P2 opens a round once 5 have accumulated or the user asks for one; P3 goes along with an adjacent feature.

> **2026-12-15 4.0.0 revision note**: this page mainly keeps the 3.0.x archive. 4.0 has made the kernel sandbox the default on all three platforms (Seatbelt / bwrap->Landlock / Windows ACL, see `docs/v3/INSTALL.md` and `docs/v3/SANDBOX-APPROVAL.md`), and has connected the protocol layer (`close-app-server`) to the GUI's `/api/events` and command negotiation (see `docs/v3/INSTALL.md`). The old entries below are not the 4.0 statement of record.

## P2 (affects judgment or misleads, but can be worked around)

| # | Symptom | Evidence / location | Suggested fix | Source |
|---|---|---|---|---|
| B-06 | ~~The protocol layer is a library, not yet connected to the existing GUI~~ **4.0 has connected it**: `/api/events` and commands negotiate through close-app-server | R18 report (historical); `docs/v3/INSTALL.md` "the protocol layer (close-app-server) is connected to the GUI" | Resolved (4.0); the old analysis below is kept only for the archive | R18 report |
| B-08 | Reconnect does not survive a process restart (`resume` gets `unknown_turn`) | The ring buffer / turn table are both in memory | **Deferred** (an explicit design boundary of the protocol layer without a host, see "Cannot fix: B-08" below; not a missing implementation) | R18 report |

## Cannot fix (with reason and impact surface)

These two are not "the impact is small", and not "we will deal with them later": they are **too much to finish within what this round allows**;
the reason and the impact surface are written down for a future round to pick up as needed. They remain on the list because the problem still exists.

### Archive (resolved in 4.0): B-06 -- switch the GUI's SSE client to the close-app-server codec

> 2026-12-15: 4.0 has completed the protocol integration (`/api/events` and commands negotiate through it; `close attach` can connect to a running app); below is the reason analysis from 3.0.x at the time, kept only as a historical archive.

**Why it could not be finished in this round.** The GUI and the protocol layer do not speak the same language, and the missing half is the **request direction**:

- The protocol layer (`close-app-server`) is **bidirectional**: the client sends `start_turn` / `cancel_turn` /
  `approval_response` / `resume`, the server returns acks and events; `Transport` is a stream that can be read and written.
- The GUI's `/events` and `/api/events` are both **one-way GET-SSE**: the browser can only receive, it cannot send commands along this stream
  (the client in `close-gui/web/app-shell.js` fixes `method: "GET"`). GUI commands go through another set of
  `POST /api/*` routes.
- The GUI's own `AgentEvent` has 44 variants while the protocol has only 11 tags; `/api/events` currently only passes through
  the 8 tags that `map_event` can map (`app_server_bridge.rs`); `command_ack` /
  `approval_request` / `hello_ack` are not on the GUI stream at all. That is exactly where the so-called "dual track" is:
  `app-shell.js` suppresses the old stream per tag via `APP_SERVER_OWNED_LEGACY`, and the two sets coexist.

So "switch to the codec" is not swapping a parser; it means doing four things at once: adding a bidirectional channel to the GUI
(WebSocket, or a POST-command + GET-SSE pair), converging the 44 events into 11 tags (or extending the protocol to 44),
moving approval and cancel onto the protocol's request/ack semantics, and then migrating every frontend branch and 13 test files that depend on the old event vocabulary.
That is a refactor spanning 3 crates + all frontend scripts, with a deletion/change surface far larger than the other 15 items of this round combined.

**Impact surface (the cost of not fixing).** Two event vocabularies will continue to exist between the protocol layer and the GUI: adding an event requires
synchronizing in three places -- `close-core/src/event.rs`, `close-gui/src/events.rs`, `close-app-server/src/event.rs` --
and missing one means "the GUI cannot see it" or "the protocol client cannot see it". Embedders (the `app_client` of `close-cli`)
use the protocol layer, the GUI uses its own stream, and the two may describe the same tool call inconsistently.
Functionally it does not affect local users: the GUI is fully usable now, and the protocol layer is for embedding and future frontends.

### Cannot fix: B-08 -- make reconnect survive a process restart

**Why it cannot be fixed.** The ring buffer (`EventLog`) and the turn table (`TurnRegistry`) both sit in memory in
`close-app-server/src/state.rs`; this is **an explicit design decision of that crate** (the module header says
"It is in memory. A process restart loses it, and a restart is not a reconnect.").
Surviving a restart would require introducing a persistence layer into this crate: its only dependencies now are
`serde / serde_json / thiserror / tokio`, with no IO or storage dependency at all; and **no production binary runs
`close_app_server::server::Server`** (only crate tests and the CLI's test module), meaning this code
currently has no real host, and neither the on-disk format nor the lifecycle has a caller to align with.

Inventing an on-disk format without a host (a file? SQLite? how long to keep it? how does it relate to the GUI's `close.db`?)
is inventing a new contract outside the protocol, beyond "fixing a defect", and would also add a piece of storage that needs long-term maintenance on a path with no users.
The docs already state this semantics clearly (`docs/v3/PROTOCOL.md` section 6
"restart: ... recovering across processes would need persistence, which this crate does not do"), and v3.0.5 added the operational meaning of "a reconnect is not a restart".

**Impact surface (the cost of not fixing).** After a process restart, a client calling `resume` with an old `turn_id` gets
`unknown_turn` (a clear error code, with a hint) and can only start a new turn; a reconnect (a new connection in the same process) is still fully resumable.
It has no impact on local GUI users: the GUI's session history lands in `close.db` and is still readable after a restart;
only embedders -- "embedding the protocol layer into their own process and expecting resume after the host restarts" -- are affected.

## Explicitly not doing (no longer discussed)

- ~~Kernel-level sandbox~~ (**4.0 has implemented it and made it the default**: macOS Seatbelt / Linux bwrap->Landlock / Windows ACL restricted token, fail-closed on probe failure; statement in `docs/v3/SANDBOX-APPROVAL.md` and `docs/v3/INSTALL.md`).
- Running several steps of code in one call (code-mode) -- `run_code` (an independent JS Context per call) already offers a restricted alternative; a JS sandbox runtime with variables persistent across calls is out of scope for this version.
- Cloud accounts / telemetry / voice / tunnels.
- TUI information-density comparison (parity only, not thickness).
- Workbench file tree "send to model" -- decided for 3.1.
- Built-in image providers (the endpoint is filled in by the user).

## Environment-related (not product defects)

- Ad-hoc signing: every reinstall asks for keychain authorization again; that is a delivery-form issue (already stated in `INSTALL.md`).
- `scripts/qa/r24_probe.py` depends on local Chrome with network access; when Chrome hangs, measure with the built-in browser instead.
- At build time the python `source` of `runtime-manifest.toml` must temporarily point outside the repository (`dir:/tmp/...`), and after the build 10 `FILL-ME` spots must be restored -- so `build-info.git_dirty` shows `tree-was-dirty-when-built`; that is a pipeline artifact and does not mean the code was not committed.
