# scripts/ — 自動化腳本（專管「抓資源、打包、產 lock」）

> 上層導覽：`../AGENT_ATLAS.md`　建置入口在根目錄 `build.sh` / `build.ps1`

| 腳本 | 作用 |
|---|---|
| `fetch-runtime-resources.sh` / `.ps1` | 依 `build/runtime-manifest.toml` 把 `url:`/`dir:` 來源（Python / WebView2 等）抓進快取；`source = "bundled"` 的 `close-cli`/`close-mcp` 是建置自己產的，這步跳過（原始碼包內資源是空佔位，沒有這步建不起來；1.0.120 起沒有 Ollama 可抓） |
| `generate-runtime-lock.py` | 產生／更新 `build/runtime-lock/<target>.json`（URL + SHA256 釘死） |
| `build-macos-dmg.sh` | macOS：對 `build.sh`/`cargo tauri build` 產出的 `.app` 做 deep ad-hoc 重簽 → `ditto` 打包 → 設卷圖示 → `hdiutil` 出 DMG（資源由 `tauri.conf.json` 的 `bundle.resources` 決定，本腳本不 stage 二進位） |
| `map-check.py` | `AGENT_ATLAS.md` 與真實目錄樹／workspace 成員／工具表的對帳；地圖漂移即退出非 0 |
| `build-windows-cross.sh` | 在 macOS/Linux 交叉編譯 `x86_64-pc-windows-msvc`（需要 clang-cl / lld-link / llvm-lib / llvm-rc） |
| `package-source.sh` | 產生中立原始碼 ZIP（剝掉個人路徑與平台二進位，資源換成 0 位元組佔位 + README） |

## 校驗門（CI 的 `static-gates` job 也跑，不需要編譯器與網路）

| 腳本 | 作用 | 何時變紅 |
|---|---|---|
| `platform-audit.py` | 掃平台獨有 API 有沒有 `cfg` 守衛 | 有一處直接用 `std::os::unix` / `libc::` 等而沒守衛 |
| `doc-claims.py` | 文件口径 vs 代码：沙箱與 `close-core/Cargo.toml` 的預設 feature、隨包資源與 `runtime-manifest.toml`/`resources/`/`bundle.resources`、安裝頁裡的版本號 | 文件寫的和代碼不一致（把口徑改回錯誤寫法就會紅；單測見 `tests/test_doc_claims.py`） |
| `verify-source-package.py` | 中立原始碼包的兩道 gate（macOS-only cfg 成對、無單一平台沙箱機制）＋ 個人路徑／二進位外洩 | 套件帶了不該帶的東西，或 allowlist 條目失效 |

## 注意

- 在 macOS **做不出 NSIS 安裝包**（缺 makensis/wine），只能出 portable ZIP；正式安裝包要在 Windows 跑 `build.ps1`。
- 交叉編譯只驗證了 PE 結構與資源，**沒在 Windows 真機跑過**。
