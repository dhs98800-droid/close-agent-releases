# close-core — 內核（專案的大腦）

**職責**：Agent ReAct 迴圈、工具註冊表與全部內建工具、模型供應商抽象、設定、
提示詞與工具手冊產生、思考強度（thinking）方言、journal 回滾與安全策略。

> 上層導覽：`../AGENT_ATLAS.md`　工程約束：`../docs/ARCHITECTURE.md`

## 關鍵檔案

| 檔案 | 內容 |
|---|---|
| `src/agent/` | ReAct 主迴圈、取消語意、重試與錯誤處理（`mod.rs` + `run_loop` / `builder` / `request` / `prompt` / `permissions` / `tools` / `media` / `compaction` / `checkpoint` / `context` / `evidence` / `wire` / `config` / `state` / `loop_guards`） |
| `src/tool.rs` | `Tool` trait、`ToolRegistry`、`FnTool`、`register_builtins` |
| `src/tools/` | 工具實作：`BUILTIN_TOOL_NAMES` 註冊 84 個名字（48 個頂層檔 + `spawn_agent/`；見 `src/tools/README.md`） |
| `src/prompts.rs` / `src/manual.rs` / `src/tool_docs.rs` | 系統提示詞組裝、工具手冊注入、工具文件自動產生 |
| `src/thinking/` / `src/probe.rs` | 各廠商思考強度方言矩陣（`registry` / `apply`）、端點探測與 host rule 優先級 |
| `src/openai_provider/` / `src/provider.rs` / `src/providers/` | 供應商實作（`capabilities` / `errors` / `request` / `provider` / `stream`）、協議選擇（`ApiWire`）與註冊 |
| `src/approval.rs` / `src/confirm.rs` / `src/fallback.rs` | 高風險調用的原地等待、影響面判定、超時回落表 |
| `src/journal/` / `src/safety/` / `src/path_policy.rs` | 寫入前 journal（`session` / `snapshot` / `index` / `undo`）、安全策略（`paths` / `risk` / `readonly`）、路徑白名單 |
| `src/session_kernel.rs` | 會話級內核狀態 |
| `src/compiler.rs` / `src/skill.rs` / `src/dynamic_tool.rs` | self_evolve：rustc 編譯、診斷解析、技能快取、動態載入 |
| `src/tokenizer.rs` | 自研 token 估算器 |
| `src/config/` / `src/event.rs` / `src/process_registry.rs` | 分層設定（`schema` / `defaults` / `keys` / `windows` / `loading`）、事件匯流排、跨會話取消登記 |
| `manual.md` | 注入提示詞的手冊模板（`{{TOOL_TABLE}}` 由註冊表填充） |
| `tests/` | `prompt_budget`、journal 隔離/中斷、工具介面稽核等硬門檻測試 |

## 禁區

- 不得改動既有工具的簽名與輸出結構（只能內部升級）。
- 不得刪除或 skip 測試。
- 改了提示詞要注意 `tests/prompt_budget.rs` 的上限（系統提示 < 16000 字元）。

## 驗證

```bash
cargo test -p close-core
cargo test --workspace
```
