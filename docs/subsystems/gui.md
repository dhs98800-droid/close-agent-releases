# Web GUI and internationalization

`close-gui` is a local axum server with an embedded, build-free web client. It
owns sessions, the agent worker thread, the SSE event stream and every browser
asset.

## Server

- `boot.rs` starts the axum server and spawns the runtime worker.
- `server.rs` registers routes and the single asset table
  `EMBEDDED_ASSETS`; API routes require the session token while the assets
  listed in the table are public. Adding a script or stylesheet requires
  updating `index.html` and this table together.
- `runtime.rs` drives the agent worker; `events.rs` defines the SSE event
  contract consumed by the client; `dto.rs` holds request/response shapes and
  key masking.
- `db.rs` owns SQLite + FTS5; `jobs.rs` owns background `bg_*` tools;
  `workspace.rs` is the second listener for the workspace panel; `export.rs`
  writes offline replay files.

## Client files

The client is five slices loaded in a fixed order: `app-core.js`,
`app-chat.js`, `app-tools.js`, `app-sessions.js`, `app-shell.js`. Each stays
at or below 4000 lines, enforced by `close-gui/tests/v300_frontend_split.rs`.
Feature modules (tool cards, todo panel, charts, workbench, review, command
palette, wizard, i18n switcher) live in their own files and are registered in
`EMBEDDED_ASSETS`.

## Internationalization

- `close-gui/web/i18n-core.js` holds the complete `en` and `zh` catalogues
  (1626 unique keys each at 4.0.0, including multi-key lines; duplicate keys
  are rejected). `en` is the key source and fallback; `zh` must carry the same
  key set.
- `close-gui/web/i18n-<code>.js` overlays provide `ja`, `ko`, `de`, `fr`,
  `es`, `pt` and `ru`. The manifest `close-gui/i18n.manifest.json` lists the
  nine locales, their CJK flag, the core slice (215 keys required in every
  locale) and the budgets: at least 16% overall coverage, at most 400 lines and
  64 KiB per locale file.
- `app-core.js` resolves the language from `?lang=`, saved `localStorage`,
  then `navigator.languages`, normalising region tags (`zh-TW`, `de_AT`).
  `window.CloseUiLang.set(code)` switches at runtime; the Settings → General
  selector (`i18n-switch.js`) binds to it.
- Missing overlay keys fall back to English. Placeholders must match the English
  source in every locale; non-CJK locales must contain no CJK/kana/hangul.
  Every visible string must resolve through the dictionary — no ad-hoc bilingual
  helper (the old `csltr` function and its substring bypass are gone).
- The gate is `close-gui/tests/v320_i18n_locales.rs` (full pair parsing, duplicate
  key rejection, coverage floor); text scanning and hardcoded-CJK rules are in
  `v313_copy_i18n.rs` (identifier-boundary aware).

## Tests

`v105_static_assets.rs` requests every asset referenced by `index.html`;
`v300_frontend_split.rs` pins slices and ordering; `v320_i18n_locales.rs`
evaluates the shipped locale files in boa; `v306_web_node_suites.rs` runs the
shipped JS test suites in-process.
