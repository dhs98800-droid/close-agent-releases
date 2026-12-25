# 打包必讀 — Close Agent 1.0.105 源碼包

> 這份文件是給「拿到 `Close-Agent-Source-1.0.105.zip` 之後要自己編譯／發佈」的人看的。
> 只要做兩件事：**(A) 填依賴**、**(B) 確認要改的路徑與標識**。其餘全部自動。

---

## 0. 先確認缺什麼

```bash
cd Close-Agent-Source-1.0.105
bash build.sh --check
```

`--check` 會逐條印出每一個還缺的依賴（名稱、要放到哪個目錄、要在哪一行填），
不會開始編譯。填入後再跑 `bash build.sh` 即可。

所有外部依賴在 ZIP 裡都是 **空目錄 + README 佔位**，不含任何二進位檔：

| 目錄（ZIP 內） | 狀態 |
|---|---|
| `close-app/resources/python/` | 空（`README-staged.md` 佔位） |
| `close-app/resources/platforms/<target>/python/` | 空（`README.md` 佔位） |
| `close-app/resources/platforms/<target>/webview2/` | 空（可選，離線安裝包才需要） |
| `close-app/resources/webview2/` | 空（`README-staged.md` 佔位） |
| `close-app/resources/cli/` | 空檔案佔位（編譯時由 build.sh 覆蓋） |
| `close-app/resources/platforms/*/` | 只有 `README.md` |
| `close-app/resources/tokenizers/*/` | 只有 `README.md`（可選，使用者自備） |

---

## (A) 要填的依賴（唯一檔案：`build/runtime-manifest.toml`）

每個 desktop target 只需要 **python**（可重定位 CPython）；Windows 另外可選
**webview2**，但那只用於**離線安裝包**——線上安裝走
`webviewInstallMode = downloadBootstrapper`，本來就會自己抓。
`close-cli` / `close-mcp` 是 `source = "bundled"`，由編譯產生，**不用填**。

| 依賴 | target | 必填 | 要填什麼 | 放到哪 |
|---|---|---|---|---|
| `python` | `macos-aarch64` | 是 | CPython 3.12（arm64），含 `bin/python3` | `close-app/resources/platforms/macos-aarch64/python/` |
| `python` | `macos-x86_64` | 是 | 同版本 CPython 3.12（**x86_64**） | `…/macos-x86_64/python/` |
| `python` | `windows-x86_64` | 是 | CPython 3.12（msvc），含 `python.exe` | `…/windows-x86_64/python/` |
| `webview2` | `windows-x86_64` | 否 | `…InstallerX64.exe`，**只給離線包** | `…/windows-x86_64/webview2/` |
| `python` | `windows-aarch64` | 是 | CPython 3.12（aarch64） | `…/windows-aarch64/python/` |
| `webview2` | `windows-aarch64` | 否 | `…InstallerARM64.exe`（**不是 X64 那個**） | `…/windows-aarch64/webview2/` |
| `python` | `linux-x86_64` | 是 | CPython 3.12（glibc，非 musl） | `…/linux-x86_64/python/` |
| `python` | `linux-aarch64` | 是 | CPython 3.12（**aarch64**） | `…/linux-aarch64/python/` |
| `python` | `harmonyos-arm64` | 否 | ohos 版 CPython（上游不存在，P2 才做） | `…/harmonyos-arm64/python/` |

填法只有兩種，二選一：

```toml
# 1) 用網址：build.sh 會下載到 build/.cache/ 再展開
source = "url:https://github.com/astral-sh/python-build-standalone/releases/download/<tag>/cpython-3.12.x+<date>-aarch64-apple-darwin-install_only.tar.gz"

# 2) 用本機目錄（相對於專案根目錄，或絕對路徑）
source = "dir:/path/to/python"
```

同時把 `sha256 = "<64 位 hex>"` 填上（`shasum -a 256 <檔案>`）。
留空可以編譯，但 `build.sh` 會警告「未固定版本」，建議發佈前固定。

**同一個事實的第二個地方**：`build/runtime-lock/<target>.json`。
`build.sh` / `build.ps1` 會呼叫 `scripts/check-pin.py <target>` 印出
`pin gate: N pinned, M unpinned, K problem(s)`；`CLOSE_REQUIRE_PINNED=1`
（`build.ps1 -Strict`）在 M>0 時直接中止。`source = "bundled"` 的項目
（close-cli / close-mcp，由本次建置編出來）本來就沒有上游可釘，**不算未固定**——
舊版把這兩筆算進去，導致 `ok` 永遠是 0、發佈流程整個被跳過。

### 建議來源（皆為官方／上游）

- Python：`python-build-standalone`（astral-sh）的 `*-install_only.tar.gz`，macOS 選 `aarch64-apple-darwin` 與 `x86_64-apple-darwin` 各一份。
- **沒有任何推理引擎要下載**（1.0.120 起 `resources/ollama/` 已移除，manifest 裡沒有 `dest = "ollama"` 的條目）。本地模型是你自己跑在別的 port 上的服務，走同一個 OpenAI 相容端點；不要為了「內建模型」再把 `ollama/` 建回來，`scripts/doc-claims.py` 會直接報紅。
- 每個 target 的 payload 放 `close-app/resources/platforms/<target>/python/`，由 `build.sh` / `build.ps1` 依 `build/runtime-manifest.toml` 的 `dest` stage 進去；**不要**直接改 `close-app/resources/python/`，那是 stage 的輸出。

---

## (B) 要改的路徑／標識（只有這幾處）

| 想改什麼 | 改哪個檔案 | 哪一行 |
|---|---|---|
| App 名稱（.app／DMG 檔名都跟著變） | `close-app/tauri.conf.json` | `"productName"` |
| Bundle ID | `close-app/tauri.conf.json` | `"identifier"`（預設 `com.close.agent`） |
| 版本號 | 根 `Cargo.toml` `version` | 唯一權威；`close-app/tauri.conf.json` 與 `build/runtime-manifest.toml` 的值由 `cargo test -p close-core --test build_config` 檢查必須一致 |
| 簽名身分 | `close-app/tauri.macos.conf.json` | `bundle.macOS.signingIdentity`（`null` = ad-hoc 簽名，本版即如此） |
| 最低 macOS 版本 | `close-app/tauri.macos.conf.json` | `bundle.macOS.minimumSystemVersion` |
| 打包人員／公司名（EULA 等） | `close-app/licenses/` | 自行替換 |
| 新增或移除編譯目標 | `build/targets.toml` | `[[target]]` 區塊（`verified = true` 才會被 build.sh 接受） |

**不需要改、也已不含任何個人路徑的地方**（1.0.104 起）：

- `scripts/build-macos-dmg.sh`：產品名讀 `productName`、版本讀 `Cargo.toml`、
  架構標籤從二進位本身用 `lipo -archs` 取得，bundle 目錄由呼叫方指定
  （`CLOSE_TRIPLE` / `CLOSE_BUNDLE_DIR`）——全部都推導，沒有寫死。
- `scripts/build-macos-universal-dmg.sh`：通用（Intel＋Apple Silicon）DMG。
- `build.sh`：把 `$HOME/.cargo` 與專案根目錄用 `--remap-path-prefix` 重新映射成
  `/cargo`、`/close-agent-src`，所以**編出來的 App 裡不會有編譯機器的家目錄路徑**，
  也讓不同機器能編出相同位元組。
- 連接埠 `8787`：可用環境變數 `CLOSE_GUI_PORT` 覆蓋；資料目錄可用 `CLOSE_CODE_HOME` 覆蓋。
- 模型與 API 端點：內建預設表，全部可在設定介面／`config.toml` 改寫，不寫死在程式裡。

---

## 3. 編譯指令

```bash
# 單一架構（host）
bash build.sh

# Apple Silicon
bash build.sh --target macos-aarch64

# Intel
bash build.sh --target macos-x86_64

# 兩者合併成一個 universal DMG（先各自 build，或加 --build 自動 build）
bash scripts/build-macos-universal-dmg.sh --build
```

輸出：

```text
target/<triple>/release/bundle/macos/Close Agent.app
target/<triple>/release/bundle/dmg/Close Agent_<version>_<arch>.dmg
target/universal/Close Agent-<version>-universal.dmg      # universal 版本
```

編譯後自檢（`build.sh` 已自動做一遍）：

```bash
lipo -archs "Close Agent.app/Contents/MacOS/close-app"     # 應含 arm64 與 x86_64
"Close Agent.app/Contents/Resources/close-cli/close" --version
"Close Agent.app/Contents/Resources/python/bin/python3.12" -V
codesign --verify --deep --strict "Close Agent.app"
python3 scripts/verify-macos-universal.py "Close Agent.app"
```

> 在 Apple Silicon 上驗證 x86_64 切片需要 Rosetta 2；若機器沒裝，
> `arch -x86_64` 會回 `Bad CPU type in executable` —— 那是機器缺 Rosetta，
> 不是打包錯誤（`lipo -archs` 有 `x86_64` 即代表切片存在）。

---

## 3b. Linux 產物（deb / AppImage）

`tauri.linux.conf.json` 指定 `targets = ["deb", "appimage"]`，所以
`bash build.sh --target linux-x86_64` 直接產出兩種包；`build.sh` 收尾會呼叫
`scripts/build-linux-packages.sh` 開箱檢查：控制欄位（Package / Version /
Depends 要有 webkit2gtk）、payload（`/usr/bin/*`、`resources/close-cli/close`、
`resources/python/`）、以及 `.desktop`（`Exec` 不能是絕對路徑）。
任何一項不對就讓建置失敗，而不是讓使用者安裝後才發現。

也可單獨跑：

```bash
bash scripts/build-linux-packages.sh --triple x86_64-unknown-linux-gnu --dist dist/
```

arm64 請在 arm64 機器（或 `docker run --platform linux/arm64`）上建；Tauri 沒有
可驗證的 Linux 交叉編譯路徑，硬編出來的包沒人能測。

---

## 4. 常見問題

| 症狀 | 原因／解法 |
|---|---|
| `target … is marked verified = false` | 表示這個 target 尚未做過完整建置。完成一次建置並實測後，把 `build/targets.toml` 的 `verified` 改成 `true`，或暫時用 `--allow-unverified`。`--check` 不會被這道門檻擋住（它什麼都不編）。 |
| `gate1: … is macOS-only and has no cfg(not(…))` | 打包驗證擋下的中立性問題：某個 macOS-only 項目在共用程式碼裡被引用。修程式，或在 `build/neutral-allowlist.txt` 寫明理由（該清單只能縮短，失效條目會讓打包失敗）。 |
| `gate2: '…' is a macOS-only sandbox mechanism` | 原始碼包裡出現舊的 macOS 專用沙箱機制。等 A 線刪掉的那幾條寫在 `build/neutral-allowlist.txt`；CHANGELOG 與歷史交接文件不在掃描範圍（歷史不改寫）。 |
| `DRIFT … lock/manifest disagreement` | `python3 scripts/generate-runtime-lock.py --verify` 發現 lock 與 manifest 不一致（名稱、版本、dest）。跑一次不帶 `--verify` 的生成器。 |
| `build.sh --check` 說 `source = "FILL-ME"` | 就是上面 (A) 沒填。 |
| DMG 掛載後 App 打不開 | 缺 `codesign --force --deep --sign -`（`scripts/build-macos-dmg.sh` 已內建 ad-hoc 重簽）。 |
| `python: cannot run` | `python` 目錄放錯架構（x86 目標要放 x86_64 的 CPython）。 |
