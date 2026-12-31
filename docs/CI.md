# CI 與跨平台建置流程

> 上層導覽：[`docs/README.md`](./README.md) · [`AGENT_ATLAS.md`](../AGENT_ATLAS.md)

| 工作流程 | 做什麼 | 會不會擋 |
|---|---|---|
| \`workflows/ci.yml\` | test 矩陣（Linux + macOS + Windows）跑 \`cargo test --workspace -- --test-threads=1\`；\`linux-compiles\` 在 Ubuntu 上 \`cargo check --workspace --all-targets\`；\`static-gates\` 跑文件／地圖／pin／平台審計／workflow 審計／雙語文檔／benchmark 結構門禁與中立性檢查 | 會（測試與門禁紅就是紅） |
| \`workflows/e2e.yml\` | 三平台 CLI 與 GUI 端到端套件（啟動契約、TUI 場景、九語言 CLI、GUI 合約與工作空間） | 會 |
| \`workflows/sandbox.yml\` | 默認策略建構的沙箱/審批測試（三平台）＋ \`platform-native\` 特性測試（macOS/Linux）＋ 平台 API cfg 審計 | 會 |
| \`workflows/package-smoke.yml\` | 打中立源碼 ZIP → 驗收 → 解包 → 在解包樹內跑全部靜態門禁與自測 | 會 |
| \`workflows/release.yml\` | 版本一致性、pin 自測、runtime lock、manifest gate、中立源碼包往返、release manifest 乾跑 | 會 |
| \`workflows/cross-platform.yml\` | 在 \`build/targets.toml\` 聲明的目標矩陣上做編譯檢查（Linux 排除 close-app） | 會 |
| \`workflows/bench.yml\` | 13 條能力與性能基準（真實 CLI/HTTP 路徑、預算門禁）＋ microkernel criterion benches 編譯 | 會（能力或預算失敗即紅） |
| \`workflows/i18n-docs.yml\` | 九語言 GUI 門禁、終端文案表、CLI 九語言端到端、雙語文檔配對與 workflow 審計 | 會 |
| \`workflows/build-macos.yml\` | macOS arm64 的 \`.app\` + \`.dmg\`，走 \`build.sh\` | 會（資源未釘死就失敗，不再靜默跳過） |
| \`workflows/build-windows.yml\` | Windows x64 的 NSIS 安裝包，走 \`build.ps1\` | 會（同上） |

## 鐵則（v1.0.98 稽核後定下，v3.0.6 補完）

三個 workflow 都必須呼叫**同一個建置入口**（`build.sh` / `build.ps1`）。
歷史上它們各自跑私有管線，導致 CI 綠燈但出貨包缺資源。

v3.0.6 補的是「綠燈」這件事本身：

- **pin 門禁只有一份實作**：`scripts/check-pin.py`。三個地方各自數
  `"sha256": ""` 的時代結束了——那些版本都把 `bundled` 的
  close-cli / close-mcp 算成未釘死，於是 `ok` 恆為 0，後面的 fetch / build /
  upload 全被 `if: ok == 1` 跳過，打 tag 得到「成功但零產物」。
- **未釘死要紅，不要綠**：`build-windows.yml` / `build-macos.yml` 現在有一步
  「A release build must have pinned resources」，`ok != 1` 就 `exit 1` 並說明
  要釘哪一筆。建置步驟自己也帶 `CLOSE_REQUIRE_PINNED=1`（`-Strict`）。
- **兩個門要分開講**：「Manifest gate」測的是資源沒填（乾淨檢出必定 exit 2），
  「Pin gate」測的是有沒有釘 sha256。舊步驟叫「Guard fires on an unpinned tree」
  卻沒傳 `CLOSE_REQUIRE_PINNED`，量到的其實是前者。
- **`linux-compiles` 只證明編得過**：`build/targets.toml` 裡 Linux 仍是
  `verified = false`，它不是發佈目標。

## 不算門的步驟

`cargo clippy -- -W ...` 只是把警告印出來，永遠不會失敗，所以步驟名稱寫
「Clippy (advisory: warnings, never blocks)」。叫它 gate 只會讓人以為它擋得住東西。
