# docs/ — 專案文件索引（專管「架構與規範」）

> 上層導覽：`../AGENT_ATLAS.md`　工程約束：`../CONTRIBUTING.md`

| 文件 | 內容 |
|---|---|
| `ARCHITECTURE.md` | L0–L4 分層、各 crate 職責、工具註冊表、self_evolve、微內核、事件匯流排、工程不變量與版本同步 |
| `USER_MANUAL.md` | 使用者手冊（CLI / GUI / 桌面版） |
| `CAPABILITY-MATRIX.md` | 本地能力覆蓋矩陣、狀態口徑與已知缺口／路線（4.4.x 口徑） |
| `CHANGELOG-4.4.0.md` | 本版交付記錄：模型可見提示詞精簡（協議/系統提示詞 ≥40%）、發布與自動更新配置統一（dhs98800-droid/close-agent-releases）、macOS app-bundle 更新包、主流廠商最新思考強度方言、個人路徑清理（隨源碼包發布） |
| `CHANGELOG-4.3.1.md` | 歷史交付記錄：CLI TUI 思考內容按每輪工具呼叫時間順序顯示（即時、close ask 文字輸出與會話回放）＋工具行/參數省略號隨終端列寬自適應並響應 resize（全平台一致） |
| `CHANGELOG-4.3.0.md` | 歷史交付記錄：GUI 彈窗授權綁定真實工具呼叫、Close 統一暫停與任務表可打開、CLI/GUI 思考內容顯示與 Markdown 渲染、CLI 隱藏可視化工具、文檔整理與 Cognition Assembly 版權署名（隨源碼包發布） |
| `CHANGELOG-4.2.2.md` | 歷史交付記錄：全平台文件拖放修復（Tauri 原生拖放路徑統一入口、文件夾/Unicode/Windows 路徑、HTML5 回退） |
| `CHANGELOG-4.2.1.md` | 歷史交付記錄：憑據槽位串擾修復（新 key 不再被舊槽位覆蓋、GUI/CLI 鏡像與緩存一致） |
| `CHANGELOG-4.2.0.md` | 歷史交付記錄：CLI 與 GUI 設置/命令面追平、Close (Beta) 優化、截圖工具遺留說明 |
| `CLI-GUI-PARITY-4.2.0.md` | 4.2.0 CLI 與 GUI 設置對照清單（已有/新增/語義對齊/仍需 GUI 的項與原因） |
| `CHANGELOG-4.1.1.md` | 歷史交付記錄：CLI 拆分後的非 Unix 條件編譯匯入修復、全倉第三方產品/項目名稱中性化、文檔與門禁對齊 |
| `CHANGELOG-4.1.0.md` | 歷史交付記錄：close-core 巨石拆分為模組目錄（全倉單檔 ≤10,000 行）、技能智能路由（中英文觸發、hint/auto/off、CLI/GUI 可見）（隨源碼包發布） |
| `CHANGELOG-4.0.4.md` | 4.0.4 交付記錄：CLI/GUI 全面映射 `[model].max_tokens`、`temperature` 等所有執行期配置欄位（統一 `AgentConfig::apply_config`）、OpenAI wire 序列化 temperature（隨源碼包發布） |
| `CHANGELOG-4.0.3.md` | 4.0.3 交付記錄：CLI 遵守 `[tools] max_turn_secs`（0 = 不限時，與 GUI 同口徑）、超時與失敗回合顯式標為失敗並顯示原因（隨源碼包發布） |
| `CHANGELOG-4.0.2.md` | 4.0.2 交付記錄：音視頻多模態（模型頁選項 / `read_media`）、Close 模式抖動修復與優化、待辦清零（doctor / completions / CLI 錯誤與退出碼）（隨源碼包發布） |
| `CHANGELOG-4.0.1.md` | 4.0.1 交付記錄：模型可見面全英、工具描述保留完整首句、介面細節打磨、版本元數據遷移（隨源碼包發布） |
| `CHANGELOG-4.0.0.md` | 4.0.0 交付記錄：10 路合併、統一工具面 83/61/17/78、已知限制（隨源碼包發布） |
| `MEMORY.md` | 長期記憶：memory_* 工具、CLI、GUI 與本地存儲位置 |
| `SKILLS.md` | Skill pack 格式、目錄與 CLI |
| `DEPENDENCIES.md` | 依賴與資料邊界：什麼進安裝包、什麼不進、零網路怎麼運作 |
| `PLATFORM-PORTS.md` | 平台邊界：哪些模組允許分平台、哪些必須共用 |
| `adr/ADR-0001-undo-coverage.md` | 設計決策記錄（ADR）；設計衝突時先查這裡，沒有結論就新增一份 ADR |

| `../CONTRIBUTING.md` | 貢獻流程與規則（雙語，配 `CONTRIBUTING.zh.md`） |
| `i18n/README.md` | 雙語文檔配對契約、`.i18n.yaml` 一致性記錄與 `scripts/i18n-docs-check.py` |
| `cli/README.md` | CLI 文檔：命令面、參考手冊與 TUI 指南（雙語） |
| `subsystems/README.md` | 子系統文檔索引：微內核、插件、Agent 循環、工具管線、會話、沙箱、App Server、MCP/LSP、GUI、CLI/TUI、Close 模式、記憶、技能（雙語） |
| `glossary.md` | 術語表（雙語） |
| `development.md` | 開發指南：工具鏈、緩存、worktree、CI 矩陣、特性開關、紅色探針（雙語） |
| `testing.md` | 測試與門禁：命令、隔離、靜態門禁、前端/i18n 測試、回歸紀律（雙語） |
| `security.md` | 安全模型：信任邊界、風險分級與審批、沙箱層、記賬與出網策略（雙語） |
| `architecture-overview.md` | v3.2 雙語架構總覽（分層、請求流、存儲、前端、i18n）；與 `architecture-overview.zh.md` 成對 |
> v3.2 新增的雙語文檔成對維護：每篇 `foo.md` 都有 `foo.zh.md` 與 `foo.i18n.yaml`；範圍見 `docs/i18n/scope.txt`，用 `python3 scripts/i18n-docs-check.py .` 校驗。

> 註：`docs/evidence/` 是原始證據日誌（可能含本機路徑），**不進**釋出原始碼包
> （`scripts/package-source.sh` 會排除）。`docs/v3/` 的工程記錄（自動化、協議、
> 安裝、沙箱審批、缺陷留檔）、`docs/CAPABILITY-MATRIX.md` 與 `docs/CHANGELOG-4.4.0.md`
> 是本版口徑的一部分，**會隨源碼包發布**，因此包內不再有指向被排除文件的斷鏈；
> 原始碼包裡同樣可讀 `docs/ARCHITECTURE.md`、`docs/WORKSPACE-PROTOCOL.md` 與程式碼本身。

```bash
# ARCHITECTURE.md 的版本標頭有測試釘住，改版本時別忘了它
cargo test -p close-core version_tests
```
