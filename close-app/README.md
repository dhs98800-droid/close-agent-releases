# close-app — 桌面殼與打包（專管「視窗、IPC、安裝包、內嵌資源」）

Tauri 2 應用外殼：開視窗、載入 `http://127.0.0.1:<port>`、註冊 IPC 命令、
權限（capabilities/ACL）、內嵌 python/cli 資源、產出 `.app` / `.dmg` / NSIS。

> 上層導覽：`../AGENT_ATLAS.md`

## 關鍵檔案

| 檔案 | 內容 |
|---|---|
| `src/main.rs` / `src/lib.rs` | 入口與 Tauri builder、`generate_handler!` 命令表 |
| `build.rs` | **ACL 命令表宣告**（`tauri_build::Attributes…commands(&[...])`） |
| `capabilities/default.json` | 權限：`allow-api-port` / `allow-pick-directory` / `allow-pick-gguf` / `allow-open-cli-terminal`、`core:window:allow-start-dragging`、macOS 專用 `remote.urls: ["http://127.0.0.1:*"]` |
| `tauri.conf.json`（+ `.macos` / `.windows` 變體） | 版本、bundle、資源映射 |
| `resources/` | `tokenizers/`、`webview2/`、`platforms/<target>/` 在樹裡；`python/`、`cli/` 由 `build.sh` 建置時產生（v1.0.120 起不再有 `ollama/`） |
| `entitlements.plist` / `icons/` / `licenses/` | macOS 權限、圖示、授權 |
| `scripts/` | `fetch-python.*` 等資源抓取腳本（v1.0.120 起不再內建引擎） |

## 最容易踩的坑

- 一旦 `build.rs` 宣告了 app manifest，`generate_handler!` 裡**每個**命令都必須被
  ACL 允許，否則前端回 `Command xxx not allowed by ACL`。
- 增／刪 Tauri 命令 → `build.rs` 與 `capabilities/default.json` **必須同步改**。
- 執行時資源路徑必須符合：macOS `Contents/Resources/python/bin/python3`、
  Windows `<exe dir>\python\python.exe`。
  v1.0.120 起不再內建推理引擎，本機模型由使用者自行啟動並以 base URL 接入。
- Python 用 python-build-standalone，**不要**用 CPython embeddable zip（缺 site-packages）。

## 建置

```bash
bash build.sh          # 根目錄，唯一入口
cd close-app && cargo tauri build   # 只建 Tauri 部分時
```
