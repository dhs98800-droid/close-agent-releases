# close-app-server 协议 v1.2

日期：2026-12-12（2026-12-15 4.0 修订：标题与 `PROTOCOL_VERSION = ProtocolVersion::new(1, 2)` 对齐，1.2 的 `serve` 消息见 §2/§5）。基线：R18。实现：`close-app-server`。

这份文档只写**有测试**的消息。`tests/doc_coverage.rs` 会读本文件：

1. 消息表里的每个 `type` 必须出现在 `ClientMessage::TAGS` / `ServerMessage::TAGS` 里，反之亦然；
2. 每行的「测试」列必须指向一个真实存在的 `fn`（在 `src/` 或 `tests/` 里）。

跑一次就能看到检查结果：

```
cargo test -p close-app-server --test doc_coverage -- --nocapture
```

## 1. 版本策略

版本是 `major.minor`，握手时取**双方都懂的较低 minor**，major 不同直接拒绝。

- **加字段不升 major**：字段必须可选（`serde(default)` + 缺省不序列化），旧客户端忽略它。
- **加新消息标签不升 major**：旧客户端遇到未知标签会报错，所以新标签只在双方都声明支持时发送（见 §5）。
- **删字段、改字段含义、加必填字段 = 升 major**。
- 1.1 新增的东西全部是可选字段或新标签：`id`、`command_ack`、`approval_request` / `approval_response`、`resume`、`capabilities`、`error.hint`、`turn_finished.detail`。
- R24 又加了两个**可选**字段（major 不变，旧客户端忽略）：
  - `tool_call_started.args.full`：参数序列化后不超过 8 KiB 时整份随帧到达。预览只有 200 字符，前端数不出补丁的 `+17 -0`；整份到达时它数的是自己看见的载荷。超过 8 KiB 的调用只有预览，前端必须把计数写成「未知」，不能数半个补丁。
  - `tool_call_finished.result`：失败时的错误信息，或成功时输出的开头（≤ 4 KiB）。前端把失败原因写在调用自己那一行的末尾，所以这段文字必须随结果到达。

## 2. 消息表

### 2.1 client → server

| 消息 | 必填字段 | 可选字段 | 测试 |
|---|---|---|---|
| `hello` | `protocol_version` | `id`、`client_name` | `handshake_answers_hello_with_hello_ack_first` |
| `start_turn` | `turn_id`、`prompt` | `id`、`mode` | `duplicate_start_returns_the_same_turn` |
| `cancel_turn` | `turn_id` | `id`、`reason` | `cancel_is_acked_and_cancelled_is_emitted_once` |
| `approve_tool` | `call_id`、`decision` | `id` | `approve_tool_round_trips` |
| `approval_response` | `id`、`decision` | 无 | `approval_allow_deny_timeout_and_duplicate_response` |
| `set_mode` | `mode` | `id` | `eight_concurrent_requests_are_correlated_by_id` |
| `resume` | `turn_id`、`from_seq` | `id`、`session` | `resume_replays_the_missing_suffix_and_only_an_overflow_resyncs` |
| `shutdown` | 无 | `id` | `shutdown_stops_reading_the_commands_queued_behind_it` |
| `authenticate` | `token` | `id` | `v12_client_and_server_messages_round_trip` |
| `ping` | 无 | `id` | `v12_client_and_server_messages_round_trip` |
| `create_session` | `session_id` | `id`、`title`、`cwd` | `v12_client_and_server_messages_round_trip` |
| `submit_turn` | `session_id`、`turn_id`、`prompt` | `id`、`mode` | `v12_client_and_server_messages_round_trip` |
| `list_sessions` | 无 | `id`、`include_archived` | `v12_client_and_server_messages_round_trip` |

**v3.2 / protocol 1.2（`close serve` 常驻守护进程）。** 1.2 只新增消息标签与可选字段，1.1 客户端协商到 1.1 后仍可照常工作。守护进程连接必须先发 `authenticate`（令牌来自 `serve.json` / `CLOSE_SERVE_TOKEN` / `--token-file`），再发 `hello`；`ping` 返回 `pong`（健康/队列深度）；`create_session` 落库并在 `serve.db` 记录 cwd；`submit_turn` 按会话 FIFO 排队，队列与每回合事件日志持久化，进程重启后未开始的排队回合自动续跑，运行中被杀的回合在恢复时补写 `error{code:"daemon_restart"}` + `turn_finished{reason:"error"}`；`resume` 从 `from_seq` 之后重放持久化事件并订阅后续实时事件。`shutdown` 让守护进程优雅退出。同一端口还提供 `GET /healthz`、`/readyz`、`/version`（不泄露令牌）。

**v3.0.5 变化（B-09 / B-10）。** 两条以前「接受并忽略」的字段现在有明确语义：

- `resume.session`：本服务端只服务一个会话。宿主用 `Server::with_session("…")` 给它起名后，字段可以填那个名字，填别的会收到 `session_unsupported` 错误（不再静默当成「就是我这个会话」）。名字为空仍然照旧工作。见 `a_resume_that_names_a_foreign_session_is_refused_not_ignored`。
- `shutdown.id`：带上 id 时，服务端在关闭前回一条 `command_ack { command: "shutdown", request_id: id }`，客户端因此知道它被看见了，而不是猜「也许写丢了」。不带 id 就不发这条 ack（没有可回带的关联 id）。见 `shutdown_acks_its_correlation_id_before_it_closes`。

`approval_response` 的 `id` 同时是审批 id 和请求关联 id：一条消息只能有一个 `id`，而回带审批 id 正好让前端把 ack 对回那次点击。

### 2.2 server → client

| 消息 | 关键字段 | 测试 |
|---|---|---|
| `hello_ack` | `protocol_version`、`server_version`、`capabilities`、`request_id` | `hello_ack_round_trips` |
| `turn_started` | `turn_id`、`seq`、`mode`、`request_id` | `turn_started_round_trips` |
| `message_delta` | `turn_id`、`seq`、`text` | `message_delta_round_trips` |
| `tool_call_started` | `turn_id`、`seq`、`call_id`、`name`、`args`（可选 `args.full`：参数整份） | `tool_call_started_round_trips` |
| `tool_call_finished` | `turn_id`、`seq`、`call_id`、`ok`、`duration_ms`（可选 `result`：失败原因/输出开头） | `tool_call_finished_round_trips` |
| `plan_updated` | `turn_id`、`seq`、`items` | `plan_updated_round_trips` |
| `context_compacted` | `turn_id`、`seq`、`tokens_before`、`tokens_after`、`level` | `context_compacted_round_trips` |
| `narration` | `task_id`、`call_id`、`text` | `narration_round_trips_with_the_fixed_shape` |
| `error` | `code`、`message`、`retryable`、`hint`、`request_id` | `four_error_fixtures_match_the_real_paths` |
| `command_ack` | `command`、`request_id`、`turn_id`、`duplicate` | `command_ack_round_trips` |
| `approval_request` | `turn_id`、`seq`、`id`、`tool`、`args_digest`、`expires_at` | `approval_allow_deny_timeout_and_duplicate_response` |
| `turn_finished` | `turn_id`、`seq`、`reason`、`detail` | `turn_finished_round_trips` |
| `pong` | `status`、`version`、`protocol_version`、`uptime_ms`、`sessions`、`queue_depth`、`request_id` | `v12_client_and_server_messages_round_trip` |
| `session_created` | `session_id`、`title`、`created_at`、`request_id` | `v12_client_and_server_messages_round_trip` |
| `session_list` | `sessions[]`（`session_id`、`title`、`created_at`、`updated_at`、`cwd`、`running`、`queued`）、`request_id` | `v12_client_and_server_messages_round_trip` |

`seq` 从 1 开始、每个回合独立递增；`seq: 0` 只用于协议级错误（不属于任何回合）。

## 3. 时序（含断线与补齐）

```
client                                     server
  |  hello {id:h1, protocol_version:1.1}     |
  |----------------------------------------->|
  |  hello_ack {request_id:h1, capabilities} |
  |<-----------------------------------------|
  |  start_turn {id:r1, turn_id:t1, prompt}  |
  |----------------------------------------->|
  |  command_ack {request_id:r1, duplicate:false}
  |  turn_started {seq:1, request_id:r1}     |
  |  message_delta {seq:2}                   |
  |  tool_call_started {seq:3}               |
  |  approval_request {seq:4, id:ap1}        |
  |<-----------------------------------------|
  |  approval_response {id:ap1, allow_once}  |
  |----------------------------------------->|
  |  command_ack {request_id:ap1}            |
  |  tool_call_finished {seq:5}              |
  |         x  连接断开（客户端只收到 seq<=2）
  |                                          |
  |  hello {id:h2}                           |
  |----------------------------------------->|
  |  resume {id:rs1, turn_id:t1, from_seq:2} |
  |----------------------------------------->|
  |  command_ack {request_id:rs1}            |
  |  tool_call_started {seq:3}   （续发）     |
  |  approval_request {seq:4}                |
  |  tool_call_finished {seq:5}              |
  |  turn_finished {seq:6, cancelled}        |
  |<-----------------------------------------|
```

## 4. 错误模型

统一形状：`{ code, message, retriable, hint }`。`code`、`retriable`、`hint` 稳定；`message` 给人看，可改。

| code | retriable | 触发 | 建议做法 |
|---|---|---|---|
| incompatible_protocol_version | false | major 不同 | 升级一侧 |
| handshake_required | true | hello 之前发命令 | 先 hello 再重发 |
| already_handshaked | false | 同一连接第二次 hello | 新开连接 |
| invalid_command | false | 必填字段为空 | 补字段 |
| unknown_command | false | 未知 type | 对照本文档 |
| unknown_turn | false | resume 一个没开始过的回合 | 用本会话的 turn_id |
| resync_needed | true | 请求的 seq 已被环形缓冲淘汰 | 丢本地缓存重建 |
| approval_expired | false | 宿主扫到期（`expire_approvals`）时构造；服务端本身不主动发 | 重新发起工具调用 |
| approval_unknown | false | 审批 id 不存在 | 等新的 approval_request |
| session_unsupported | false | `resume.session` 指向本连接没有服务的会话（v3.0.5 B-09） | 留空该字段，或为该会话另开服务端 |
| handler_error | false | handler / 领域层失败，且它的自定义 code 不在本表内（v3.0.5 B-11） | 读 `message`：里面保留了原始 code 与原因 |

**B-11：code 是封闭表。** 以前 handler 返回的 `code` 是自由字符串，前端没有分支可写，handler 里一个笔误就等于新造了一个 code。现在所有领域错误都过一遍 `ErrorCode::from_wire`：本表认识的 code 原样通过，其余一律收敛成 `handler_error`，原始 code 与说明放回 `message`（形如 `some_new_thing: the domain said no`），并附带该 code 的 `hint`。前端只需要按本表分支。见 `an_unknown_domain_code_collapses_to_handler_error_and_keeps_its_words` 与 `the_error_table_is_closed_and_every_code_has_a_wire_spelling`。

四类典型错误各有一条 fixture（`close-app-server/tests/fixtures/errors/`）：版本不符、未知命令、审批过期、回合不存在；`four_error_fixtures_match_the_real_paths` 同时核对 fixture 与真实产生路径。

## 5. 能力表

`hello_ack.capabilities` 是本构建实现的能力名。前端按它降级，不要试探。

| 能力 | 含义 | 实现证据 |
|---|---|---|
| request_id | ack / error / turn_started 回带请求 id | `eight_concurrent_requests_are_correlated_by_id` |
| resume | 从 from_seq+1 续发，只有淘汰才 resync | `resume_replays_the_missing_suffix_and_only_an_overflow_resyncs` |
| approval | 审批是一等消息，超时 fail-closed | `approval_allow_deny_timeout_and_duplicate_response` |
| cancel | cancel 必 ack，cancelled 只发一次 | `cancel_is_acked_and_cancelled_is_emitted_once` |
| idempotent_start | 同一 turn_id 重发不新建回合 | `duplicate_start_returns_the_same_turn` |
| error_hint | 每条协议错误都有 hint | `every_advertised_capability_has_a_mechanism` |
| serve | v1.2 守护进程：鉴权、ping、会话与持久队列 | `v12_negotiates_down_and_advertises_serve_capability` |

没有 `image`、`canvas`：协议里没有承载图片或画布的消息，声明了就是骗人。

## 6. 兼容与边界

- **1.0 客户端**：不发 `id`、不认 `capabilities`、不调 `resume`。服务端协商到 1.0 后**不发送 `command_ack`**；`approval_request` 由 handler 发出，1.0 会话的 handler 不应使用它。它看到的流与 R17 完全一致。见 `a_legacy_client_runs_a_turn_with_only_the_minimal_fields`。
- **1.1 客户端**：收到 ack；`start_turn` / `cancel_turn` / `approval_response` 各自被关联。
- **重连**：`resume` 只补事件，不重启回合；终态事件只在日志里出现一次，续发不会重复。嵌入式宿主必须让新旧连接共享同一个 `SessionState`（`Server::with_state`），`Server::new` 每次都是空会话。
- **重启**：环形缓冲和回合表都在内存里。进程重启不是重连，状态会丢；要跨进程恢复需要持久化，本 crate 没做。
- **审批超时**：到期自动 deny；回合以 `turn_finished { reason: "error", detail: "approval_timeout" }` 收尾。没有后台定时器的宿主需要在自己的循环里调用 `expire_approvals`。
- **取消**：服务端只负责 ack、去重和「终态只发一次」；`turn_finished` 由 handler 用 `TurnStream` 发出（seq 的所有权仍在 handler）。
- **传输**：JSONL 与 SSE 是同一套消息的两种封帧。SSE 写 `data: <json>` 单行帧，与 GUI 现有 `/api/events` 一致；读入容忍注释、`event:`、`id:` 和多行 data。
