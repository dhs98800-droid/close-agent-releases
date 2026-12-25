# Close Agent 4.2.2

4.2.2 修复 Windows 上“把文件拖进窗口上传/附加”不生效的问题，并把文件拖放统一为全平台同一套入口（Windows / macOS / Linux 均生效，仅普通浏览器使用 HTML5 回退）。本版是缺陷小版本，不引入云端能力、账号登录、平台限定依赖；源码树保持平台中立。本版交付只有 DMG（不再压 DMG ZIP）＋中立源码包 ZIP＋安装说明＋CHANGELOG＋REVIEW-PROMPT。

## 1. 问题与根因（为什么 Windows 失效）

用户 2026-12-23 19:08 反馈：拖拽文件放入窗口在 Windows 上不生效，要求全平台统一生效。

定位结果：

- 桌面壳 `close-app/src/lib.rs` 用 `WebviewWindowBuilder` 创建主窗口，**没有关闭 Tauri v2 默认开启的原生拖放处理器**（`drag_drop_handler_enabled = true` 是默认值，窗口由 Rust 代码创建，不经过 `tauri.conf.json` 的 window 配置）。
- 前端 `close-gui/web/app-shell.js` 此前**只在 `window` 上监听 HTML5 `dragover` / `dragenter` / `dragleave` / `drop`**，从 `e.dataTransfer.files` 取文件。
- Tauri v2 在原生拖放处理器开启时，Windows WebView2 会关闭外部拖放（`AllowExternalDrop`），原生 OLE 拖放事件被 Tauri 接管，**HTML5 `drop` 事件不会触发、`dataTransfer.files` 为空**；macOS WKWebView 仍能收到 HTML5 事件，所以表现为“Mac 能用、Windows 拖进去没反应”。这正是 Tauri 文档里 “Disabling it is required to use HTML5 drag and drop on the frontend on Windows” 的已知行为。
- 同时旧实现只处理 `dataTransfer.files`，对**文件夹**、清理后的原生路径、多文件/文件夹批量导入没有后端路径处理；Windows 盘符/反斜杠/UNC/中文路径也没有专门覆盖。

## 2. 修复内容（全平台统一入口）

桌面端不再依赖 HTML5 `dataTransfer`，统一改为 **Tauri 原生拖放事件 → Rust 转发路径 → 共享导入命令 → 同一条附件发送链路**：

- **桌面壳（`close-app/src/lib.rs`）**：
  - 保留 Tauri 原生拖放处理器开启（不调用 `disable_drag_drop_handler`），在 `app.run` 统一处理 `WindowEvent::DragDrop` 的 `Enter` / `Over` / `Leave` / `Drop`。
  - `Drop` 时用 `serde_json` 把 `Vec<PathBuf>` 序列化成 JSON 数组，经 `window.__closeNativeDrag("drop", paths)` 交给前端（反斜杠、引号、Unicode 名称原样通过，仅这一段有平台差异）。
  - 初始化脚本注入 `window.__CLOSE_NATIVE_DND__ = true`，让前端 HTML5 监听让位，避免同一拖放被导入两次。
  - 新增 `import_dropped_paths(paths, sessionId)` Tauri 命令（同时在 `build.rs` 应用清单、`generate_handler!`、`capabilities/default.json` 的 `allow-import-dropped-paths` 与生成的权限文件四处同步声明）。
- **共享导入器（`close-gui/src/drop_import.rs`）**：
  - 仅用 `std::fs` / `std::path`（无平台限定依赖），Windows 盘符/反斜杠/UNC/`\\?\` 路径、macOS/Linux 路径、Unicode 名称一视同仁。
  - 支持**多文件与文件夹递归导入**（固定排序、深度/数量上限 200、跳过目录符号链接防循环）；单个文件上限 200MB（与 `/api/upload` 一致），空文件、缺失路径、过大文件逐条返回错误而不丢弃其余可用文件；复制到 `attachments/<session>/`，返回与上传接口相同的 `{path, name, mime, size}`。
  - 路径清洗：去成对引号、拒绝空串/NUL、会话 id 走既有净化逻辑，防止 `../` 逃逸。
- **前端（`close-gui/web/drop_import.js`、`app-shell.js`、`app-tools.js`）**：
  - 新模块 `drop_import.js` 作为唯一入口：`window.__closeNativeDrag(phase, paths)` 处理 over/leave 的拖拽高亮与 drop 后的附件导入（`showError` + 既有 `upload.fail` 提示错误）；纯函数 `normalizePaths` / `basename` / `importResult` / `attachmentFromImported` 可单测。
  - 导入后的附件以 `__preuploaded` 元数据加入 `pendingAttachments`，显示文件名/图标 chip，发送时 `uploadAttachments` 直接复用已存路径元数据——与“选择文件”上传后的发送行为完全一致。
  - 普通浏览器（无 `__CLOSE_NATIVE_DND__` 且无 Tauri 桥）保留 HTML5 回退，并用 `webkitGetAsEntry` 递归展开拖入的文件夹；`dragover` 设置 `dropEffect = "copy"`，`setDropActive` 统一 over/leave/drop 的高亮状态。
  - 未改动现有 `<input type=file>` 选择文件流程与文本粘贴/输入处理。

## 3. 回归测试（可复现）

- `close-gui/tests/v422_drop_paths.rs`（7 项，真实文件系统 + 隔离 `CLOSE_CODE_DATA_DIR`）：单文件落盘、Windows 路径/UNC/引号/Unicode 名称与 MIME、多文件、文件夹递归与确定性排序（含嵌套空文件报错）、缺失/空/重复路径部分成功、空输入与会话 `../` 防逃逸、200 文件上限。
- `close-gui/tests/v422_drop_frontend.rs`（3 项，boa 进程内执行真实 `web/drop_import.js`）：Windows/UNC/Unicode 路径归一与去重、导入结果到 chip 元数据映射与错误保留、桌面原生入口 + HTML5 回退接线静态核对。
- `close-gui/src/drop_import.rs` 单元测试 2 项：跨平台 basename/Windows 绝对路径判定、引号/空路径清洗。
- `close-app/tests/v422_drag_drop.rs`（5 项）：原生拖放处理器保持开启且处理 `WindowEvent::DragDrop` 四阶段、桥接脚本含路径 JSON 转发与 `__CLOSE_NATIVE_DND__`、命令在 build.rs/生成宏/ACL/权限文件四处注册一致。
- `close-app/src/lib.rs` 单元测试 `drag_bridge_script_keeps_windows_and_unicode_paths_intact`：Windows 反斜杠、引号与中文路径经 JSON 往返保持原样。
- 反向探针：新测试移植回 4.2.1 基线（d5ab546）独立 `CARGO_TARGET_DIR` 运行均为红色（详见交付日志）。
- 未删除/跳过任何既有测试，未加 `#[ignore]`，未放宽断言。

## 4. 版本与元数据

- 全域版本 4.2.2：根与成员 `Cargo.toml`、`Cargo.lock`、`CORE_VERSION`、`close-app/tauri.conf.json`、`build/runtime-manifest.toml`、`build/runtime-lock/*.json`、SDK 清单、`COMMIT.txt`、`AGENT_ATLAS.md`、`AI_HANDOFF.md`、`docs/ARCHITECTURE.md`、`docs/README.md`、`docs/v3/INSTALL.md`、`README.md`、`gen_handoff.py`，并重生成全部 `HANDOFF.md`。
- `v110_prompt_pack` 快照仅因提示词头部版本串 4.2.1 → 4.2.2 移动，按既有规则重录三组哈希，未放宽断言或预算。

## 5. 验证

- 定向回归（隔离 `CLOSE_CODE_DATA_DIR`、`--test-threads=1`）全部通过：`v422_drop_paths` 7/7、`v422_drop_frontend` 3/3、`close-app` 库单测 8/8（含 `drag_bridge_script_keeps_windows_and_unicode_paths_intact`）与 `v422_drag_drop` 5/5；`close-gui` 库内 `drop_import::tests` 2/2（随全量测试执行）；既有 GUI 关键套件（`v300_frontend_split`、`v105_static_assets`、`v320_i18n_locales`、`v306_web_node_suites`、`v311_ime_shortcuts`、`v313_g04_setup_wizard`、`v400_qa_defects`、`v421_key_slot_crosstalk`）全部通过。
- 全量 `cargo test --workspace --no-fail-fast -- --test-threads=1`（隔离 `CLOSE_CODE_HOME`/`CLOSE_CODE_DATA_DIR`、`CLOSE_CODE_KEYRING=memory`）：**364 个测试块，5592 passed / 0 failed / 6 ignored**；完整日志见交付目录 `logs/05-workspace-test.log`。
- 静态门禁：platform-audit、doc-claims、map-check、local-only-audit、i18n-docs-check、workflow-audit、generate-runtime-lock --verify、brand-check、check-pin、scripts/tests 全部 0 不符；自研源码单文件 ≤10000 行；clean HEAD（4.2.2 提交）打出的源码包 `verify-source-package.py` PASS（见 `logs/03-verify-source.log` 与 `source-verify.json`）。
- 交付范围（按用户 2026-12-23 20:02 最终指示）：仅重新交付中立源码包 ZIP 与文档，不构建 DMG、不生成 DMG ZIP、不安装；`logs/`、`SHA256SUMS.txt`、`FILE-SIZES.txt` 已同步更新。反向探针未在最终交付前执行（如实记录）。
