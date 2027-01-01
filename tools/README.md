# tools/ -- Packaging helper tools

> Parent guide: `../AGENT_ATLAS.md`

## `sfx/`

Small tool that wraps a portable self-contained ZIP into a **single self-extracting exe** (`make-sfx.sh`, `src/main.rs`).

**Deliberately excluded from the workspace** (root `Cargo.toml`
`exclude = ["tools/sfx"]`), otherwise `cargo build --workspace` would build it for every target.
Build it standalone:

```bash
cd tools/sfx && cargo build --release
```
