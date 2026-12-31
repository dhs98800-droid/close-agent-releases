# Close Agent 5.2.2

Organization: **NullVektor**. Release date: 2026-12-30. This is a fast patch release for one reported GUI defect in the model edit sheet, plus the version bump. The runtime loop logic, verification policy, sandbox defaults and prompt structure are unchanged. Local-first, offline-capable, platform-neutral; no cloud account, sync, or cloud-vendor specialization is added.

## 1. Opening the edit sheet no longer flashes the Model name field

Report: in the GUI, open Settings, then click the edit (gear) button on a specific model row. The Model name field at the top of the edit sheet suddenly lights up and then fades out.

Root cause: `editProfileToForm()` in `close-gui/web/app-chat.js` still carried the highlight from the old flat settings form: it added the `form-flash` class to the `.set-row` wrapping the Model name input and scheduled its removal 1300 ms later. `style.css` defined `.form-flash` as a 1.3 s keyframe animation from the accent tint to transparent. When the edit sheet opened, the field therefore received an accent background for 1.3 seconds and then lost it. Nothing else on the top bar or in the sheet changed.

Fix:
- `close-gui/web/app-chat.js`: `editProfileToForm()` no longer adds `form-flash`, no longer schedules its removal, and no longer scrolls the settings pane to the field. The edit sheet already opens with the Model name field at the top, so no highlighting is needed. Every other prefill step (name, base URL, API key placeholder, model, vendor, wire, context, reasoning, vision/video/audio, thinking dialect) is unchanged.
- `close-gui/web/style.css`: removed the now-unused `.form-flash` rule and its `@keyframes form-flash` definition.

Tests (node): `close-gui/web/tests/model_settings_stability.test.js` adds two cases:
- `opening the edit sheet never flashes the Model name row`: opens the edit sheet for a saved profile, asserts the Model name row keeps a plain `set-row` class, no `form-flash` (or any animation) class is applied, no 1300 ms removal timer is scheduled (the only timer is the 30 ms focus handoff), and reopening the sheet stays flash-free.
- `the retired form-flash animation is gone from the stylesheet and client`: asserts `style.css` no longer contains `form-flash` and `app-chat.js` no longer adds or removes that class.

Verification in a real browser (Chromium via the built-in web server): the same three-step interaction (open Settings, click the edit button on the first model row) was observed frame by frame on the Model name row. Before the fix the row changed to `set-row form-flash`, computed animation `form-flash`, background `rgb(238, 240, 255)`, fading toward transparent and dropping the class after about 1.3 s. After the fix the row stays `set-row` with no animation, no accent background and no class change for the whole observation window.

## 2. Version

Workspace crates, `close-core` `CORE_VERSION`, the app manifest and bundle metadata, runtime lock and manifest, SDK packages, `AGENT_ATLAS.md`, `docs/ARCHITECTURE.md` and `COMMIT.txt` are all at 5.2.2.
