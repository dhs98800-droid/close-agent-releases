# v3.0 事件流实测记录（2026-12-11）

环境：main@99bc47d，本地 `target/debug/close-gui`，隔离 `CLOSE_CODE_HOME=/tmp/close-qa-home`，
固定 `CLOSE_API_TOKEN`，内置浏览器打开 `http://127.0.0.1:8787`。

## 实测到的网络行为

| 请求 | 结果 |
|---|---|
| `GET /events` (EventSource) | 200，持续连接；每条 AgentEvent 即时到达 |
| `POST /app-server/events` | **404**（后端不存在该路由；全仓库仅 app.js 出现） |
| `GET /api/sessions/running` | 每 ~2s 轮询 |
| `GET /api/subagents` | 每 ~2s 轮询 |
| `GET /api/jobs` | 每 ~2s 轮询 |
| `GET /api/workspace/stream` | 长轮询，约 1.2s 一轮 |

## 时序测量（页面内探针：EventSource 帧时间戳 vs MutationObserver 卡片插入时间戳）

- `tool_call_preparing` 与卡片插入同毫秒；
- `tool_call_started` → 带参数卡片 ≤ 64ms；
- `tool_call_finished` 与状态收口同毫秒。

结论：**文字流与工具流已经是事件驱动的，不存在 3 秒批量延迟**。

## 协议流为空的三个独立原因

1. 客户端路径写成 `/app-server/events`，后端只提供 `GET /api/events`；
2. 客户端用 `POST` + ndjson，而后端是 `GET` + SSE；
3. 后端首帧 `type` 是 `hello`，客户端只处理 `hello_ack`，即使连上也永远不会进入 live。

## 由此得到的真实缺陷

“半拍”来自**右侧栏/顶栏的轮询**：子代理、后台任务、运行中会话、workspace 流每 2–3 秒
才刷新一次。它们本该由协议流驱动（`appServerSubscribe` 已写好，但流是死的）。

## Phase 1 的验收口径（据此修改）

- 协议流连上后，侧栏/子代理/后台任务不再依赖 2–3s 轮询；
- 5 秒内未收到 `hello` 或流中断 → 回退到 `/events` + 轮询，界面可用；
- 恢复后自动回到事件流（不能一次降级就永久放弃）；
- 切换时刻不重复渲染（按 turn_id/seq 去重）。