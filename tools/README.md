# tools/ — 打包輔助工具

> 上層導覽：`../AGENT_ATLAS.md`

## `sfx/`

把 portable 自包含 ZIP 包成**單檔自解壓 exe** 的小工具（`make-sfx.sh`、`src/main.rs`）。

**刻意被排除在 workspace 之外**（根 `Cargo.toml` 的
`exclude = ["tools/sfx"]`），否則 `cargo build --workspace` 會為每個 target 都去建它。
獨立建置：

```bash
cd tools/sfx && cargo build --release
```
