# build/ — 建置依賴清單（專管「非 Rust 的二進位資源從哪來」）

發行時需要的 Python / tokenizer 詞表 / close-cli / close-mcp / WebView2 全部登記在這裡。
（1.0.120 起**沒有 Ollama 這一筆**：安裝包不再附推理引擎，見 `../close-gui/src/boot.rs:363-365`。）
**一份原始碼 ZIP 建出所有平台**，靠的就是這三個檔。

> 上層導覽：`../AGENT_ATLAS.md`　流程細節：`../BUILD.md`

| 檔案 | 作用 |
|---|---|
| `runtime-manifest.toml` | 唯一資源清單。每筆 `[[runtime]]`：`name` / `target` / `version` / `source`（`dir:`、`url:`、`bundled`）/ `sha256`（空 = 未釘版本，會警告）/ `required`。標 `FILL-ME` 的項目必須先填，否則 `build.sh` / `build.ps1` 直接中止並告訴你缺哪一筆。 |
| `targets.toml` | 支援的建置目標：決定要 stage 哪個 `close-app/resources/platforms/<runtime_dir>/`、套哪個 `tauri.<os>.conf.json`、傳哪個 Cargo target triple。 |
| `runtime-lock/<target>.json` | 各平台已釘死的依賴 URL + SHA256。與 manifest 的一致性由 `scripts/generate-runtime-lock.py --verify` 檢查；釘死狀態由 `scripts/check-pin.py <target>` 判定（`source = "bundled"` 的條目不算未固定）。 |

## 乾淨檢出不是「可直接編」的狀態（這是設計，不是壞掉）

原始碼包裡 python 的 `source` 是 `FILL-ME`，所以乾淨檢出上：

    bash build.sh --check --target macos-aarch64
    -> exit 2，印出 MISSING python (required)

（原始輸出見開發樹的證據目錄，不隨源碼包。）
同一次執行會先印 pin 門禁的結論（`pin gate: 3 pinned, 0 unpinned`）：
「資源沒填」和「資源沒釘」是兩件事，exit 2 來自前者。

兩個不改動版控檔案的做法：

1. `bash scripts/fetch-runtime-resources.sh --target macos-aarch64`（讀 manifest/lock，strict 模式驗 sha256）
2. `CLOSE_RUNTIME_SOURCE_PYTHON=dir:/abs/path/to/python bash build.sh`

**不要**為了編譯去改 `build/runtime-manifest.toml`：曾經有一個發佈樹就是這樣帶著
`source = "dir:/tmp/r21-python"` 出去的，換一台機器就編不動。

## 換平台／升版本時要動的地方

1. 在 `targets.toml` 加 `[[target]]`。
2. 在 `runtime-manifest.toml` 填該 target 的 `source` 與 `sha256`。
3. 用 `../scripts/generate-runtime-lock.py` 重新產生 `runtime-lock/<target>.json`。

> 原始碼包刻意不含二進位資源：`close-app/resources/` 只留 `platforms/` 與佔位 README
> （目前是 `tokenizers/`、`webview2/`）；`python/` 由 `build.sh` 依
> `build/runtime-manifest.toml` 的 `source` 抓（也可先跑
> `../scripts/fetch-runtime-resources.sh` / `.ps1` 進快取），`cli/` 由 build 自己產出
> （manifest 裡是 `source = "bundled"`）。`resources/ollama/` 不存在，也不該被建回來
> （v1.0.120 起不再有 Ollama 引擎）。
