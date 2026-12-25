# v3.0 十八项缺陷：现在是什么现象

> **历史快照，勿作当前口径。** 本页是 2026-12-11 的 v3.0 基线记录，仅作留档。
> 2026-12-15 的 4.0.0 已实现：三平台默认内核沙箱、定时任务/目标/团队/工作流、长期记忆、图片生成、`present`/文档工具、`ask` 全自动化旗标、`serve` 守护进程、9 个 Settings 标签、33 个 TUI 命令等；当前口径见 `README.md`、`docs/USER_MANUAL.md`、`docs/CAPABILITY-MATRIX.md` 与 `docs/CHANGELOG-4.0.0.md`。

记录时间：2026-12-11。基线 `99bc47d`（2.2.1），本轮提交见 `git log --oneline`。
实测环境：隔离实例（`CLOSE_CODE_DATA_DIR=/tmp/close-qa-data`、独立的 `CLOSE_CODE_HOME`），
本地模型 `qwen4-35b-a3b`（127.0.0.1:8084），内置浏览器操作 8799 端口。

图例：**已实证** = 有跑通的现场证据；**已修未实证** = 代码与测试都在，但没在真实界面里跑出那一刻；
**未做** = 本轮没有改动。

> **2026-12-13 复核（v3.0.6 文档对齐）**：下表里被判为不成立的三处已就地更正并标日期——
> #16「CLI 落后 GUI」（`close-cli/src/parity.rs` + `main.rs` 的 30 处 `parity::` 分发），
> 第 75 行缺口清单里的「Linux/Windows 无真沙箱」（默认构建**所有平台**都没有内核沙箱：
> `close-core/Cargo.toml` `default = []`，macOS 后端在 `platform-native` 后面，见
> `close-core/src/sandbox.rs:103-105` 与 `134-144`），以及「还没做的」里仍把 #16 当待办的写法。
> 表内其余行是 2026-12-11 当场实测的记录，保持原样，不作追溯改写。

| # | 缺陷 | 现在是什么现象 | 状态 |
|---|---|---|---|
| 1 | 侧栏「⋯」点开是白板 | 菜单三行（重命名 / 置顶 / 删除）是 1.6.1 的修复，本轮未触碰该代码，也未回归点击 | 未回归 |
| 2 | 双击标题变重命名 | 单击=切换、双击=重命名是 1.6.2 的选择；本轮未触碰 `app.js` 里那段行点击判定 | 未回归 |
| 3 | 「新建任务→Close」不新建 | `POST /api/close/session?new=1` 每次都建新会话。本轮实测：新建得到 `2cf07009…`，与既有会话不同；老库仍可直接打开（无迁移要求） | 已实证（后端路径） |
| 4 | 简报段落过几秒自己收回 | 1.7.0 的「签名不变不重绘 + 展开态跨重绘存活」仍在 `close-rail.js`；本轮未重跑该交互 | 未回归 |
| 5 | Close 会话永远叫「Close」 | 病根：建会话时标题写死 `"Close"`，而命名流程只把 `"New chat"/"new"/""` 当未命名，第一行就 return。改为按会话类型判断哨兵后，实测同一会话标题从 `Close` 变成 **任务派发** | **已实证** |
| 6 | Close 不拆不派 | 修掉 `worker_down` 后实测：给一个目标 → 计划 1 个任务 → 派发到独立会话 → done → 汇报（`/api/close/state` 的 brief 有完整链路，任务卡显示「已完成 1/1」） | 已实证（单任务规模） |
| 7 | 工具行太空 | 病根：行首摘要只认 `code/path/query`，而 `run_shell` 的主参数是 `command`，于是只剩标签或原始 JSON。现在行首直接是 `$ cargo test --workspace --no-fail-fast`，编辑显示文件路径、搜索显示 pattern，多行命令折成一行；耗时仍在行尾 | **已实证** |
| 8 | 工具太多太像 | `MODEL_EXPOSED_TOOLS` 现有 **22** 个入口（清单写 18），实现仍是 **43** 个——暴露面收敛了，实现没有合并 | 部分 |
| 9 | Markdown 表格列宽塌陷 | 2.0 的 `width: max-content` + 单元格 `min-width` 仍在；本轮只新增了图表块的宽度规则，未触碰表格 | 未回归 |
| 10 | 界面半拍才动 | 病根不是工具流（实测工具事件与卡片插入同毫秒），而是右侧栏的 2–3 秒轮询。`/api/events` 协议流此前三处独立错误（路径、方法、握手名）导致永远连不上；修好后右侧 rail 改为事件驱动（250ms 合并刷新），并保留 2s tick 兜底 | 已修未实证 |
| 11 | 右侧只有任务列表 | 工作台新增「子代理」tab：每个子代理一行（状态点 / 任务 / 步数 / 调用数 / 跳动的耗时），点开就地显示实时日志。面板走事件流（`window.AppServer.subscribe`），只有流降级时才退回 2s 轮询、且只在标签可见时。同时修掉「工作台与 Close 侧栏同时打开时正文被挤成竖排」（现在正文 483px，rail 自动让位） | **已实证**（空态、切换、布局；无运行中子代理可看实时日志） |
| 12 | 顶栏只有标题和模型 | 原有：子代理计数、后台任务计数、更新提示三个 chip。本轮新增「终端」「交付物」两个入口，点开直接进对应 tab | **已实证**（终端入口切到 terminal tab） |
| 13 | 设置页稀薄 | 实际有 6 个面板：模型 / 用量 / 通用 / 安全 / 顾问 / 工具，开关写配置并热加载。**未**按「偏好 / 插件 / 管理 / 编码 / 归档」五组重组 | 部分 |
| 14 | 回答里不能插图 | 新增 `chart-block.js`：````chart` 围栏 + 小 JSON → bar/line/pie SVG，插在句子里。解析失败降级为源码并给一行提示。实测 4 柱/4 轴标签、前后文字都在 | **已实证** |
| 15 | 审批是弹窗浮层 | `tool_card.js` 本来就是行内卡片（Allow once / 拒绝，就地变灰再确认），不是弹窗。本轮未触发真实审批 | 已存在未实证 |
| 16 | CLI 落后 GUI | ~~本轮没动 CLI~~ **（2026-12-13 复核：此结论已被代码推翻）** `close-cli/src/parity.rs`（1022 行）把 GUI 的读写面搬进终端，`main.rs` 有 30 处 `parity::` 分发，覆盖 `session list/fork/revert/archive/search/new/show/rename/pin/delete/truncate`、`settings show/set`、`plan`、`jobs`、`undo`、`changes`、`files ls/cat`、`allowlist`，全部读写 GUI 自己那份 `close.db` 与 config，不另做一套存储 | **已修（不在本轮）** |
| 17 | 收不到更新通知 | 机制齐全且确实是 GitHub 驱动的：`update.rs:159` 请求 `https://api.github.com/repos/{owner/name}/releases/latest`，之后签名校验、下载、安装、失败回滚、顶栏 chip 都在。缺的是「已发布 Release + 配好 repo」这个外部条件，本轮无法端到端实测 | 机制在，未实证 |
| 18 | 没有图片生成 | 没有实现。`openai_provider.rs` 里的 `image` 全部是**视觉输入**（把图片作为 `image_url` 发给模型），没有任何 `/images/generations` 之类的生成调用，也没有对应工具 | **未做** |

## 顺手修掉的（不在清单里，但挡住了上面几条）

- **模型切换后 `worker_down`**：`POST /api/model` 让 worker 线程 panic——在异步上下文里构造 `reqwest::blocking::Client` 并 drop 它内部的 tokio runtime，正是 tokio 明令 panic 的用法。切一次模型，之后每次请求都回 `worker_down`，直到重启。改为在阻塞池里重建 provider。
- **右侧双面板挤压**：workbench 与 Close rail 同时打开时正文只剩约 100px，中文变成一字一行的竖排。工作台打开期间 rail 让位，`#stage` 有宽度下限。
- **源码包并不中立**：打包脚本会把 CHANGELOG、审查提示词复制进 zip，且历史上漏掉了 14 个 `CHANGELOG-*`、4 个 `HANDOFF-*`、`AI_HANDOFF.md` 和对照页。改为强制排除并断言缺席。

## 工程层（E1–E7）

| 项 | 现状 |
|---|---|
| E1 每个模块都有调用点 | 本轮修的 `reload_providers_into` 是真实调用点；其余未系统审计 |
| E2 任何提交都能单独构建 | 本轮两个提交在提交前都跑过 `cargo check`/`build` |
| E3 无 cfg 守卫的平台 API | `platform-audit.py`：93 命中 / **0 处无守卫** |
| E4 前端单文件 ≤4000 行 | **未达成**：`app.js` 约 14,900 行。本轮新增功能全部落在新文件（`chart-block.js`、`workbench.js`），没有继续加长 |
| E5 一件事只有一条路径 | 未系统处理 |
| E6 测试失败先改实现 | 本轮遵守：裸 `border-radius:10px` 改为圆角令牌；i18n 缺键补齐；提示词哈希按新内容重录并在测试里写明唯一原因 |
| E7 接了就要真的执行 | `/api/events` 客户端此前指向不存在的路由，属于「接了但空转」；本轮接通 |

## 四条绿线（本轮末态）

- `cargo test --workspace --no-fail-fast`：**131 个测试目标全部 ok，0 failed**（此前唯一的失败是新增标签缺 i18n 键，补齐后重跑通过）。
- `cargo check --workspace` / `cargo check -p close-core --features platform-native`：0 error。
- `python3 scripts/platform-audit.py`：0 处无守卫。
- `python3 scripts/verify-source-package.py /tmp/pkg/Close-Agent-Source-2.2.1.zip`：**PASS**（620 条目）。

## 还没做的（按价值排序）

1. 前端拆分（E4）：`app.js` 14.9k → 4k 以内。这是后面所有 UI 改动的成本来源。
2. 设置五组重组（#13）。（#16 CLI 对齐已由 `close-cli/src/parity.rs` 完成——2026-12-13 复核）
3. 图片生成（#18）：需要 provider 的 `/images/generations` 路径与一个新工具。
4. 断流实验（#10 的行为验收）：杀掉 `/api/events`，确认降级与自动切回。
5. 发布一个 GitHub Release，实测更新提示（#17）。
6. 源码注释里的对照说法：48 个文件里出现竞品名（多为注释）。文件名层面已清理，内容层面未清理。

## 更正（2026-12-11 二次实测）

上面「还没做的」以及第八节缺口里，有三处与代码不符，已按实测更正。留着这条更正，是为了避免后续维护者重复核查已经修好的条目。

| 原说法 | 实际 |
|---|---|
| 没有 jobs 索引（缺口 B） | 已有：`close-gui/src/jobs.rs:1993 api_jobs`、`GET /api/jobs`（`server.rs:289`）、`register_job_tools`、`reconcile_orphans` |
| 权限规则不能运行时写入（缺口 D） | 已有：`PUT /api/permission_rules`（`server.rs:282`）、启动时 `seed_permission_env_from_file`（`server.rs:168`）把规则文件灌成环境变量。未验的是界面按钮到文件的端到端 |
| 内核 0 个事件发射点，前端只能轮询（第八节表末行） | 内核确实不发，但 GUI 层自己发：`close-gui/src/runtime.rs` 多处 `state.broadcast(AgentEvent::…)`，推送链路是真的 |

仍然成立的缺口：交付物索引（C）、内核与 GUI 事件双轨（应合成一条）、模型可见工具 21 个而非清单写的 18、**内核级沙箱（所有平台，不只是 Linux/Windows；默认构建只有进程内白名单，口径见 `docs/v3/INSTALL.md`）**、无图片生成、无定时任务。

判据定义与七条主线的对表在 `~/Desktop/开发/Close-Agent-3.0-能力对表.md`（不在仓库内，避免竞品名进源码包）。

## 前端模块化：三轮未达成，决定不做

记录时间：2026-12-11（R5 结束时）。三轮分别是 R2-B、R3-A、R4-E，三次都没有落地。

### 现在是什么样

- `close-gui/web/app-*.js` 五个文件共 14,900 行左右，**`import`/`export` 计数为 0**；
- `index.html` 仍按顺序用 19 个普通 `<script>` 加载，五个文件共享同一个全局词法作用域；
- 没有 `legacy.js`，没有 `scripts/module-graph.py`；
- 文件是按行数在顶层接缝处切开的五段，不是有边界的模块：改 A 段里的一个函数名，B 段在运行时才炸。

### 为什么没做成（如实记录，不是辩解）

1. **规模**：五个切片有 882 个顶层声明、85 条顶层副作用语句（其中 `app-shell.js` 独占 67 条，是启动接线）。
   把它变成无环 ESM，必须先把这些副作用提进显式的 `init()`，再建 import 图；这是一次重写，不是一次改名。
2. **验证成本**：判据要求「删掉任意一个文件，只有真 import 它的文件报错；界面行为逐项不变」。
   每次尝试都要在真实浏览器里逐项回归（工具行、图表、降级、设置写盘、断流恢复），而每一轮的时间都用在了别处。
3. **风险不对称**：半成品的 ESM 会让页面直接白屏（模块求值期 TDZ），比「五个经典脚本」差得多。
   三轮我都选择了不留下半成品。

### 决定

**不再排第四轮。** 前端保持现状：五个文件、经典脚本、共享全局。
今后若要做，起点不是改文件头，而是先在 `app-shell.js` 里把 67 条接线语句收进一个 `boot()`，验证一次；
再逐个切片加显式导出，最后才换 `type="module"`。

### 保留下来的风险（不是 module-graph.py 能替代的那种）

- **没有作用域边界**：五段共享一个全局，重名即覆盖，且只有运行时才暴露。快照测试能钉住 `toolLine` 这类纯函数，钉不住「谁改了全局的 `state`」。
- **顺序即依赖**：`index.html` 里的 `<script>` 次序是隐式契约，调换顺序不会有编译错误，只会在某个分支里 undefined。
- **无法做 tree-shaking 或惰性加载**：整份前端一次性求值，任何一段的顶层抛错都让页面停在启动页（`boot-guard.js` 只是兜底提示）。
- **并行改动会互相踩**：两个人同时改不同职责的代码，仍可能在同一文件里冲突。
- **单文件行数**：`app-shell.js` 2,290 行、`app-chat.js` 3,931 行，仍在 4,000 行预算内，但没有继续变小的机制。

### 已经做到的替代约束

- 每个切片有明确的职责注释；
- 新增能力优先落在独立文件（`chart-block.js`、`workbench.js`、`image-settings.js`），五段主文件的增长被压住；
- 纯逻辑（`toolLine`、`railSignature`、`formatGroupDuration`）都有可执行的快照测试，能钉住行为。

