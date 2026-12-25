# close-core/src/tools — 84 個註冊工具（模型可調用的工具）

一個檔案一支工具（少數檔案註冊多個名字，例如 `git.rs`）。全都實作
`close_core::tool::Tool`，由 `close-core/src/tool.rs` 的 `register_builtins()` 註冊，
並**自動**被注入工具手冊與系統提示詞（硬約束 I4）。要新增工具：在這裡加檔 +
更新 `BUILTIN_TOOL_NAMES`，**不要手改任何工具清單文件**。

模型可見的文字一律英文、無 CJK（描述、參數描述、錯誤與提示）；每條描述的第一句是一句完整英文
句子（≤96 字元），系統提示索引、工具表、wire 摘要與 `tool_help` 都保留完整首句，截斷時整行省略、
不會只剩工具名（`close-core/tests/model_surface_english.rs` 把關）。

模型看到的不是全部：`MODEL_EXPOSED_TOOLS` 對每個能力只暴露一個入口，其餘仍註冊、仍可用。
歷史 transcript 用舊名呼叫時，只有「參數形狀真的能轉換」的名字才經 `TOOL_ALIASES`
落到暴露工具（目前 4 個：`edit_file`／`multi_edit`／`smart_read`／`smart_grep`）；
其餘 19 個列在 `ALIAS_RETIRED`，各自跑自己的實作——換名不換參會給出成功但錯誤的答案，
那比報錯更糟。

## 分類速查

| 類別 | 檔案 |
|---|---|
| 讀取／探索 | `read_file.rs`、`read_media.rs`（能力門控，僅在模型宣告 video／audio 時注入）、`list_dir.rs`、`glob_files.rs`、`grep_files.rs`（含 `find_symbol`／`find_references`，LSP 優先）、`directory_tree.rs` |
| 寫入／修改 | `apply_patch.rs`、`write_file.rs`、`edit_file.rs`、`multi_edit.rs`、`smart_apply.rs`（含 `smart_read`／`smart_grep`）、`smart_patch.rs`、`delete_file.rs`（進 trash） |
| 執行 | `run_shell.rs`、`cargo_exec.rs`、`python_exec.rs`、`smart_test.rs` |
| 網頁／瀏覽器 | `fetch_page.rs`、`web_search.rs`、`browser.rs`、`screenshot.rs`、`show_image.rs` |
| 上下文／輔助 | `context_window.rs`、`smart_context.rs`、`json_query.rs`、`calc.rs`、`todo_write.rs`、`categorize_session.rs`、`file_session.rs`、`tool_help.rs` |
| 協作／擴充 | `spawn_agent.rs`、`self_evolve.rs`、`ask_user.rs`、`git.rs`、`consult_advisor.rs`、`use_skill.rs`、`view_task.rs`、`generate_image.rs` |
| 工作空間 | `workspace.rs`（`workspace_open`／`workspace_act`／`workspace_read`） |

完整「檔案 → 工具名」對照在 `AGENT_ATLAS.md` §5，並由 `scripts/map-check.py` 與
`BUILTIN_TOOL_NAMES` 對帳。

## 注意

- 所有寫入類工具必須**先 journal 再落盤**。刪除是可恢復的，位置由
  `close-core/src/paths.rs` 決定（資料根下的 `close_trash/<task>/`），不要在工具裡自己拼路徑。
- `screenshot` 只接受既有檔案的 `path:`（螢幕擷取已停用）。
- 執行時額外註冊的工具（`recall`、`plugin__<id>`、`mcp__<server>__<tool>`）由
  `close-gui` 在 `close-gui/src/runtime.rs` 註冊，不在這個資料夾。
