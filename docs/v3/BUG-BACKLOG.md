# 已知问题清单（BUG BACKLOG）

更新于 2026-12-13（v3.0.5 清账后）；2026-12-17 4.0.2 复核：无新增未处理 P0/P1/P2。
**这里只记不修**；攒够了按批次处理。
规则：P0/P1 随时插队；P2 攒满 5 条或用户点名时开一轮；P3 跟随相邻功能一起做。

> **2026-12-15 4.0.0 修订说明**：本页主要保留 3.0.x 的留档。4.0 已把内核沙箱设为三平台默认（Seatbelt / bwrap→Landlock / Windows ACL，见 `docs/v3/INSTALL.md` 与 `docs/v3/SANDBOX-APPROVAL.md`），并已把协议层（`close-app-server`）接入 GUI 的 `/api/events` 与命令协商（见 `docs/v3/INSTALL.md`）。下列旧条目不作为 4.0 现状口径。

## P2（会影响判断或误导，但可绕过）

| # | 现象 | 证据 / 位置 | 建议修法 | 来源 |
|---|---|---|---|---|
| B-06 | ~~协议层是库，尚未接入现有 GUI~~ **4.0 已接入**：`/api/events` 与命令通过 close-app-server 协商 | R18 报告（历史）；`docs/v3/INSTALL.md`「协议层（close-app-server）已接入 GUI」 | 已解决（4.0），下方旧分析仅留档 | R18 报告 |
| B-08 | 断线续传不跨进程重启（`resume` 得 `unknown_turn`） | 环形缓冲/回合表都是内存态 | **保留**（协议层无宿主的明确设计边界，见下面「不能修：B-08」；非实现缺失） | R18 报告 |

## 不能修（附原因与影响面）

这两条不是「影响不大」，也不是「以后再处理」：它们是**在本轮允许的范围内做不完**，
写清原因和影响面，供下一轮按需立项。清单里保留它们，是因为问题依然存在。

### 留档（4.0 已解决）：B-06 — 把 GUI 的 SSE 客户端切到 close-app-server 的 codec

> 2026-12-15：4.0 已完成协议接入（`/api/events` 与命令通过它协商，`close attach` 可连运行中的 app）；以下为 3.0.x 当时的原因分析，仅作历史留档。

**为什么不能在本轮修完。** GUI 与协议层说的不是同一套话，而缺的一半是**请求方向**：

- 协议层（`close-app-server`）是**双向**的：客户端发 `start_turn` / `cancel_turn` /
  `approval_response` / `resume`，服务端回 ack 与事件；`Transport` 是一个可读可写的流。
- GUI 的 `/events` 与 `/api/events` 都是**单向 GET-SSE**：浏览器只能收，不能沿着这条流发命令
  （`close-gui/web/app-shell.js` 的客户端固定 `method: "GET"`）。GUI 的命令走的是另一批
  `POST /api/*` 路由。
- GUI 自己的 `AgentEvent` 有 44 个变体，协议只有 11 个 tag；`/api/events` 目前只是把
  `map_event` 能映射的 8 个 tag 旁路出去（`app_server_bridge.rs`），`command_ack` /
  `approval_request` / `hello_ack` 根本不在 GUI 流上。所谓「双轨」正是这里：
  `app-shell.js` 用 `APP_SERVER_OWNED_LEGACY` 按 tag 抑制旧流，两套并存。

所以「切到 codec」不是换一个解析器，而是同时做四件事：给 GUI 加一条双向通道
（WebSocket 或 POST-命令 + GET-SSE 的配对）、把 44 个事件收敛到 11 个 tag（或把协议扩到 44）、
把审批与取消改走协议的 request/ack 语义、再迁移所有前端分支与 13 个依赖旧事件词汇的测试文件。
这是一次跨 3 个 crate + 全部前端脚本的重构，删改面远大于本轮其余 15 条之和。

**影响面（不修的代价）。** 协议层与 GUI 之间会继续存在两套事件词汇：新增一个事件需要在
`close-core/src/event.rs`、`close-gui/src/events.rs`、`close-app-server/src/event.rs` 三处
同步，漏一处就是「GUI 看不见」或「协议客户端看不见」。嵌入方（`close-cli` 的
`app_client`）用的是协议层，GUI 用的是自己的流，两边对同一次工具调用的描述可能不一致。
功能上不影响本机用户：GUI 现在是完整可用的，协议层是给嵌入与未来前端用的。

### 不能修：B-08 — 让断线续传跨进程重启

**为什么不能修。** 环形缓冲（`EventLog`）与回合表（`TurnRegistry`）都在
`close-app-server/src/state.rs` 的内存里，这是**该 crate 的明确设计**（模块开头就写着
「It is in memory. A process restart loses it, and a restart is not a reconnect.」）。
要跨重启，需要给这个 crate 引入一套持久化层：crate 现在的依赖只有
`serde / serde_json / thiserror / tokio`，没有任何 IO 或存储依赖；而且**没有任何生产二进制运行
`close_app_server::server::Server`**（只有 crate 测试与 CLI 的测试模块），也就是说这段代码
目前没有真实宿主，落盘格式与生命周期都没有可以对齐的调用方。

在没有宿主的前提下自己发明一套落盘格式（文件？SQLite？保留多久？与 GUI 的 `close.db`
关系如何？），属于发明协议以外的新契约，超出「修缺陷」的范围，也会在没有使用者的路径上
增加一处需要长期维护的存储。文档已经把这条语义写清楚（`docs/v3/PROTOCOL.md` §6
「重启：……要跨进程恢复需要持久化，本 crate 没做」），v3.0.5 又补了「重连不是重启」的操作含义。

**影响面（不修的代价）。** 进程重启后，客户端拿旧的 `turn_id` 调 `resume` 会得到
`unknown_turn`（错误码明确、有 hint），只能重新开始一个回合；重连（同一进程内换连接）仍然完整可续。
对本机 GUI 用户没有影响：GUI 的会话历史落在 `close.db`，重启后照样能看；
受影响的只有「用协议层嵌进自己的进程、并期望宿主重启后还能续传」的嵌入方。

## 明确不做（不再讨论）

- ~~内核级沙箱~~（**4.0 已实现并设为默认**：macOS Seatbelt / Linux bwrap→Landlock / Windows ACL 受限令牌，探测失败 fail-closed；口径见 `docs/v3/SANDBOX-APPROVAL.md` 与 `docs/v3/INSTALL.md`）。
- 一次调用跑多步代码（code-mode）——`run_code`（每次调用独立 JS Context）已提供受限替代；跨调用持久变量的 JS 沙箱运行时不在本版范围内。
- 云账号 / 遥测 / 语音 / 隧道。
- TUI 信息密度对照（只做对等，不做厚度）。
- 工作台文件树「发给模型」——已决定 3.1。
- 内置图片供应商（端点由用户填）。

## 环境相关（不是产品缺陷）

- 临时签名：每次重装都会重新要求钥匙串授权，这是交付形态问题（`INSTALL.md` 已写明）。
- `scripts/qa/r24_probe.py` 依赖本机 Chrome 联网；Chrome 挂起时改用内置浏览器测量。
- 构建时 `runtime-manifest.toml` 的 python `source` 需临时指向仓库外目录（`dir:/tmp/...`），构建后必须还原 10 处 `FILL-ME`——所以 `build-info.git_dirty` 会显示 `tree-was-dirty-when-built`，这是流水线产物，不代表代码未提交。
