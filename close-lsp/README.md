# close-lsp -- LSP client (owns "symbol lookup")

Provides the LSP backend for `find_symbol` / `find_references`: try a real language server first,
and fall back to text search if there is no result within 5 seconds (word-boundary matching in `close-core`'s `grep_files`).

> Parent guide: `../AGENT_ATLAS.md`

- `src/`: LSP connection, document sync (a file is `didOpen`ed only once, then `didChange` carries an increasing version),
  position parsing, and `shutdown` / `exit` cleanup when the connection ends (bounded, never hangs `Drop`)
- `src/bin/close-lsp-mock.rs`: fake language server for tests (bin name `close-lsp-mock`),
  pointed to by `tests/` via `CLOSE_LSP_CMD`; the `lsp_bridge` tool itself lives in `close-plugins` and
  calls this crate's `find_symbol` / `find_references` directly, not through this bin
- `tests/`: `lsp_e2e.rs` (fake server exercising `workspace/symbol` + references),
  `doc_sync.rs` (`didOpen` / `didChange`), `graceful_shutdown.rs`, `reader_stop.rs`

Note: the fallback path must keep "word-boundary matching", otherwise `find_symbol` will match substrings by mistake.

The comparison tests for the LSP and plain-text paths live in `close-core/tests/lsp_consistency.rs` (cross-crate,
not in this directory's `tests/`).

```bash
cargo test -p close-lsp
```
