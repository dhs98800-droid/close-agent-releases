# Web GUI 与国际化

`close-gui` 是一个本地 axum 服务，内嵌无需构建的 Web 客户端。它拥有会话、
agent worker 线程、SSE 事件流以及全部浏览器资产。

## 服务端

- `boot.rs` 启动 axum 服务并拉起运行时 worker。
- `server.rs` 注册路由与唯一的资产表 `EMBEDDED_ASSETS`；API 路由需要会话令牌，
  而资产表中登记的静态资产是公开的。新增脚本或样式必须同时更新 `index.html`
  与这张表。
- `runtime.rs` 驱动 agent worker；`events.rs` 定义客户端消费的 SSE 事件契约；
  `dto.rs` 持有请求/响应形状与 Key 掩码。
- `db.rs` 拥有 SQLite + FTS5；`jobs.rs` 拥有后台 `bg_*` 工具；
  `workspace.rs` 是工作空间面板的第二个监听口；`export.rs` 写出离线回放文件。

## 客户端文件

客户端是固定顺序加载的五个切片：`app-core.js`、`app-chat.js`、
`app-tools.js`、`app-sessions.js`、`app-shell.js`。每片不超过 4000 行，由
`close-gui/tests/v300_frontend_split.rs` 强制。功能模块（工具卡、待办浮层、
图表、工作台、审阅、命令面板、向导、语言切换）各自成文件并登记进
`EMBEDDED_ASSETS`。

## 国际化

- `close-gui/web/i18n-core.js` 持有完整的 `en` 与 `zh` 文案表（4.0.0 时各
  1626 个唯一键，含同一行多键；重复键会被拒绝）。`en` 是键来源与回退；
  `zh` 必须拥有同一键集合。
- `close-gui/web/i18n-<code>.js` 叠加文件提供 `ja`、`ko`、`de`、`fr`、
  `es`、`pt` 与 `ru`。清单 `close-gui/i18n.manifest.json` 列出九门语言、各自的
  CJK 标记、核心切片（每门语言必须翻译的 215 个键）与预算：整体覆盖率至少 16%，
  单个语言文件不超过 400 行且不超过 64 KiB。
- `app-core.js` 依次从 `?lang=`、已保存的 `localStorage`、`navigator.languages`
  解析语言，并归一化地区标签（`zh-TW`、`de_AT`）。`window.CloseUiLang.set(code)`
  在运行时切换；设置 → 通用中的选择器（`i18n-switch.js`）绑定到它。
- 叠加文件缺失的键回退到英文。每门语言的占位符必须与英文源一致；非 CJK 语言
  不得出现任何 CJK/假名/谚文。所有可见文案都必须走字典——不再允许临时双语
  助手（旧的 `csltr` 函数及其子串绕过已移除）。
- 门禁是 `close-gui/tests/v320_i18n_locales.rs`（全文成对解析、拒绝重复键、覆盖率
  下限）；文本扫描与硬编码 CJK 规则在 `v313_copy_i18n.rs`（按标识符边界匹配）。

## 测试

`v105_static_assets.rs` 请求 `index.html` 引用的每个资产；
`v300_frontend_split.rs` 钉住切片与顺序；`v320_i18n_locales.rs` 在 boa 中执行
随包发布的语言文件；`v306_web_node_suites.rs` 在进程内运行随包发布的 JS 测试
套件。
