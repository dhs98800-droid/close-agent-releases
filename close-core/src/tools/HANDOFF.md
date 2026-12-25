# close-core/src/tools — 84 個內建工具

每個檔案一個工具，實作 `crate::tool::Tool`（`spec()` + `run()`）。

## 這裡有什麼

- 檔案/文字：`read_file` `write_file` `edit_file` `multi_edit`（v3.0 系列）
  `list_dir` `glob_files` `grep_files` `directory_tree` `delete_file`
- 執行：`run_shell` `cargo_exec` `python_exec` `smart_test`
- 智慧搜尋/讀取：`smart_read` `smart_grep` `smart_context` `smart_apply` `smart_patch`
- 網路/瀏覽器：`web_search` `fetch_page` `browser` `screenshot` `show_image`
- 代理協作：`spawn_agent` `ask_user` `todo_write` `categorize_session`
- 版本控制：`git_status` `git_diff` `git_restore`
- 其他：`calc` `json_query` `find_symbol` `find_references` `self_evolve`（動態工具宿主）
- 補丁：`apply_patch`（FREEFORM patch，可改名／刪檔，全有全無）
- 上下文：`context_budget` `new_context_window` `context_checkpoint`
- 圖像：`generate_image`
- 工作空間：`workspace_open` `workspace_act` `workspace_read`
- 顧問／技能／看板：`consult_advisor` `use_skill` `view_task`（v4.1.0 起系統提示詞列 AVAILABLE SKILLS 目錄，`close-core/src/skill_route.rs` 按用戶輸入自動給 use_skill 提示或 auto 載入 body，跳過時一次輕提示）
- 自動化編排：`schedule_create` `schedule_list` `schedule_view` `schedule_edit` `get_goal` `create_goal` `update_goal` `team_task_create` `team_task_list` `team_task_get` `team_task_update` `workflow` `ralph`
- 終端／程式／交付物：`terminal_open` `terminal_send` `terminal_read` `terminal_signal` `terminal_close` `terminal_list` `run_code` `present`
- 文件：`document_read` `document_create` `document_convert` `document_render` `document_recalculate`
- 會話／工作區查詢與背景作業：`session_search` `session_event_search` `session_trace` `session_event_trace` `session_event_read` `list_session` `list_workspace` `job_list` `job_output` `job_kill`
- 共享主機面（另 17 個，總計 78 模型可見）：`recall` `memory_write` `memory_search` `memory_list` `memory_delete` `fork_agent` `delegate_external_agent` `close_plan` `close_dispatch` `close_status` `bg_start` `bg_read` `bg_append` `bg_stop` `bg_list` `lsp_bridge` `mcp_bridge`
- 子行程：`child_proc.rs` — 行程群組 + 不 join 的管線讀取（**所有會 spawn 的工具有靠它**）
- `file_session.rs` — read-before-write 與 CAS 基線（**所有寫入工具都靠它**）

## 怎麼用

新增工具 → 寫 `xxx.rs` → 在 `mod.rs` 的 `BUILTIN_TOOL_NAMES` 與
`register_builtins()` 各加一行（數量大寫在陣列型別上，忘了會編不過）。

## 改這裡的注意事項

1. 寫入類工具必須：`file_session::was_read` → CAS 比對 → 寫 → `record_write`。
2. 會改檔案的工具要加進 `agent/permissions.rs` 的 `is_side_effecting()`，否則不會有 undo。
3. 說明文字會被 `tool_docs::wire_summary` 取**完整第一句**送上 wire（不再按 200 字元硬截，也不截成殘句）；
   第一句保持一句完整英文、≤96 字元（系統提示索引 / 表格 / `tool_help` 都靠它）；
   `tool_help` 超出 6500 字元時整行省略，**不可只列工具名**。
4. 模型可見文字一律英文、無 CJK（描述、參數描述、錯誤/提示文字）；UI/CLI 的 i18n 文案才保留中文。
   由 `close-core/tests/model_surface_english.rs` 把關。

## 版本與依賴

- 版本：全 workspace 統一，源頭是根 `Cargo.toml` 的 `[workspace.package] version`，
  以及 `close-core/src/lib.rs` 的 `CORE_VERSION`、`close-app/tauri.conf.json`。
  三者被測試 `every_user_visible_version_source_agrees` 綁死，改一處必須改全部。
- 依賴全部留空：真正的第三方二進位（Python / 模型權重）不在源碼包裡，
  由 `build/runtime-manifest.toml` 宣告、`scripts/` 的下載腳本拉取。
  實際版本與放置位置見 `docs/DEPENDENCIES.md`。
- 編譯：`cargo build --workspace`；測試：`cargo test --workspace`（必須全綠）。
