# close-gui/web — 聊天介面（前端，專管「使用者看到與操作的畫面」）

純 HTML / CSS / JS，**沒有建置步驟、沒有框架、沒有 npm**；整包用
`include_str!` 的方式編進 `close-gui` 二進位，所以改這裡必須重編 Rust。

> 上層導覽：`../../AGENT_ATLAS.md`　逐檔職責：`../../AGENT_ATLAS.md` §6.2

## 主程式：五片，固定順序

客戶端主程式已從單一 `app.js` 拆成五片，由 `index.html` 依序載入，並由
`close-gui/tests/v300_frontend_split.rs` 釘住（每片 ≤4000 行、順序不變、拼接總量不減）：

| 檔案 | 內容 |
|---|---|
| `app-core.js` | 第 1 片：狀態、SSE 連線、通用工具函式 |
| `app-chat.js` | 第 2 片：訊息渲染、Markdown、思考區塊 |
| `app-tools.js` | 第 3 片：工具卡、工具行、diff |
| `app-sessions.js` | 第 4 片：會話列表、切換、搜尋 |
| `app-shell.js` | 第 5 片：外殼、設定面板、啟動 |

舊版單一 `app.js` 已拆分為五片；定位請按函式名檢索，不要依賴舊行號。

## 其餘檔案

| 檔案 | 內容 |
|---|---|
| `index.html` | 單頁骨架 + 腳本載入順序（順序有測試） |
| `style.css` | 全部樣式（含動效 token、`.ref-think` 思考區塊換行） |
| `tool_card.js` / `tool_text.js` | 即時與回放共用的工具卡建構器 / 工具列文案 |
| `todo-panel.js` | todo 面板（`todo_write` 的 UI） |
| `subagent_group.js` | 子 agent（`spawn_agent`）分組顯示 |
| `error_list.js` / `chart-block.js` | 錯誤清單 / 內聯圖表 |
| `workspace.js` / `workspace_bridge.js` / `workspace.css` | 工作空間面板、頁內 postMessage 橋、面板樣式 |
| `ws-tabs.js` / `workbench.js` / `review.js` / `side-chat.js` / `canvas.js` | 分頁幾何 / 工作台 / 審閱 / 側聊 / 畫布 |
| `sidebar-ia.js` / `close-rail.js` / `squircle.js` / `image-settings.js` / `boot-guard.js` | 側欄 / Close 側軌 / 圓角 / 圖片設定 / 啟動看門狗 |
| `services-panel.js` | v3.2 設定 → 服務：服務註冊表、插件生命週期、Profile 分層與 HMR 狀態，插件列開關（`GET /api/services`、`POST /api/services/plugin/toggle`、`POST /api/profile/reload`） |
| `marked.min.js` / `hljs.*` / `katex.*` | 內附的 Markdown、語法高亮、TeX（vendored，勿改） |
| `icons.svg` | 圖示 sprite |
| `tests/` | 前端測試（Node 與真實瀏覽器） |

## 禁區

- 卡片／動效 token 與工具卡片進場動畫**不可改**（硬約束 I5）。
- 使用者可見字串必須 `en` 與 `zh` 兩份都存在。
- 靜態資源免 API token；一旦打 `/api/*` 要帶上 `window.__API_TOKEN__`。
- 新增任何腳本／樣式：`index.html` + `close-gui/src/server.rs` 的 `EMBEDDED_ASSETS` +
  `close-gui/tests/v105_static_assets.rs` 三處同時改，否則瀏覽器 401/404。

## 驗證

```bash
cargo test -p close-gui        # 前端契約測試在 close-gui/tests
```
