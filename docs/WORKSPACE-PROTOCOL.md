# 工作区协议（v1.0.109-C）

> 这份文档是**契约**，不是说明文。改 `close-core/src/workspace.rs` 里的
> `WorkspaceItem` / `PROTOCOL_VERSION` 之前必须读它。
>
> 背景：1.0.107–1.0.108 的工作区是「工具广播一个事件，指望页面接住」。
> 页面一旦漏帧、被遮挡、正在 reload，工具就整份预算烧光。1.0.109 把这条路
> 改成 **服务端队列 + 带序号的 item 日志 + 面板拉取认领**，界面降级为渲染器。

## 1. 三句话

1. **工具不投递，只排队。** `workspace_open/act/read` 把请求 park 进服务端队列，
   然后等答案；投递由面板主动拉取完成。
2. **日志负责「发生了什么」，队列负责「现在能干什么」。** 前者可重放、可渲染，
   后者带所有权、可执行。两者**绝不能混用**：重放日志永远不能触发动作。
3. **界面是渲染器。** 面板只做两件事：按 `item.type` 渲染日志、按 `pending`
   认领并执行。

## 2. 两个流

`GET /api/workspace/stream?since=<cursor>&claim=<panelId>&wait_ms=<n>`

| 字段 | 含义 | 用途 |
|---|---|---|
| `protocol` | 协议版本（当前 **2**） | 页面先握手，版本不符就拒绝驱动 |
| `cursor` | 服务端已分配的最大序号 | 客户端记它当 `since` |
| `items[]` | 序号 > `since` 的日志条目 | **渲染** |
| `truncated` | `since` 落在日志窗口之外 | 客户端必须重置渲染状态 |
| `pending[]` | 本面板此刻可认领的请求（含 `claim` 字段） | **执行** |
| `desired_seq` / `desired` | `open` 的幂等兜底槽位 | 与日志同一条 poll 送出 |
| `claimed_by` | 服务端记录的认领者 | 诊断 |

`wait_ms` 是长轮询：没有东西可给时服务端**挂住**这个调用（上限 10 s，60 ms 粒度），
期间持续刷新心跳。客户端稳态因此不需要任何 `setInterval` ——
被遮挡的 WebKit 节流的是定时器，不是已发出请求的回调。

## 3. item 形状

```json
{"type":"request",  "seq":1, "request_id":"…", "kind":"read|act|open",
 "payload":{…}, "timeout_ms":12000, "arrived_ms":0}
{"type":"answered", "seq":2, "request_id":"…", "ok":true, "result":{…}}
{"type":"expired",  "seq":3, "request_id":"…", "reason":"why it failed"}
{"type":"deferred", "seq":4, "request_id":"…"}
```

- `request` 在 park 时写入，**早于**任何投递。
- `answered` 的 `result` 就是页面回传的 JSON 原文，也是工具返回值 —— 日志和模型
  看到的东西不可能不一致。
- `expired` 的 `reason` 与工具拿到的那句话**是同一份字符串**。
- `deferred` 只用于 `open` 的 desired 兜底（它幂等，允许第二条通道）。

序号严格递增且永不复用；这是 `since=<cursor>` 安全的前提。

## 4. 认领规则（独占执行）

一个请求同一时刻只能属于一个面板。

| 状态 | 问 `claim` 的人 | 结果 |
|---|---|---|
| 无主 | 任何面板 | `new` —— 归它 |
| 被自己占、< 1.5 s | 自己 | `skip` |
| 被自己占、≥ 1.5 s | 自己 | `redeliver` —— 它可能 reload 过，忘了 |
| 被自己占、无时间戳 | 自己 | `redeliver` |
| 被别人占、< 6 s | 其他面板 | `skip` |
| 被别人占、≥ 6 s | 其他面板 | `steal` —— 那个页面已经死了 |

常量：`REDELIVER_MS = 1500`、`CLAIM_TTL_MS = 6000`
（`close-gui/src/workspace.rs`；纯函数 `claim_decision()` 有单测）。

`POST /api/workspace/result` 收 `{request_id, owner, result}`。`owner` 与服务端记录的
认领者不一致时**仍然接受**（先回答者胜），但会写一条 warn ——
两个窗口抢同一个请求是可观测事件，不是静默竞争。

## 5. 失败语义（不许撒谎）

| 情况 | 工具看到 | 时长 |
|---|---|---|
| 面板在线 | 页面 JSON | 立即 |
| 面板在线但不接 | `did not answer within N ms` + 「已重发两次」 | ≤ 工具预算 |
| 心跳过期（遮挡/JS 死） | 同上，但写明「上次心跳 N ms 前」并让人点到最前 / 重开应用窗口 | **≤ 2.5 s** |
| 进程里从未有面板 | 「No panel has ever connected」 | ≤ 2.5 s |
| `open` 无人接 | `{ok:true, via:"state-sync"}` + 日志 `deferred` | ≤ 3.75 s |

## 6. 客户端契约（写新客户端时照抄）

1. `GET /hello` 拿 `protocol`；不是 2 就别驱动面板。
2. 记住 `cursor`（本实现存在 `localStorage` 的 `close.workspace.v1` 里）。
3. 循环 `GET /stream?since=cursor&claim=<自己的稳定 id>&wait_ms=1200`，
   成功就**立刻再发**，失败指数退避（600 ms → 4 s）。
4. `items` 按 `seq` 升序**只做渲染**；`truncated` 为真就重置渲染状态并从 0 重新取。
5. `pending` 里没见过的 `id` 才执行（本实现用 128 条 `JOB.seen` 去重）。
6. 执行完 `POST /result`，带自己的 `owner`。
7. **永远不要**从 `items` 里执行动作 —— 那是重放历史，会重复点击。

## 7. 改动规则

- 改 item 形状 / 增删字段 → `PROTOCOL_VERSION` +1，并在本文档 §3 同步。
- 加能力（如 `annotate`）→ 加进 `CAPABILITIES`，页面用 `hello.capabilities` 判存在。
- 旧页面遇到新服务端：只要 `protocol` 不等就必须退化成只读，不许猜。
- `api_desired` 保留为兼容入口（无游标、只列待办）；新代码用 `api_stream`。

## 8. 已知边界

- 日志是**进程内**的，重启即空；跨重启的回放要靠 SQLite 会话历史，不在本协议范围。
- 日志上限 256 条，超出后 `truncated` 为真，客户端重置而不是补齐。
- 像素级截图仍拿不到（跨源 iframe），嵌入的页面代理只能读 DOM —— 这是浏览器的同源模型，
  与协议无关。
