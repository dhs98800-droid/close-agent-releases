# App Server 协议

`close-app-server` 是内核桥接层与所有前端共享的、传输无关的线协议。它刻意不
依赖 `close-core` 或 `close-gui`。

## 模块

- `PROTOCOL_VERSION` 位于 `close-app-server/src/protocol.rs`；握手发送 `hello`，
  并在 `hello_ack` 中要求主版本号相等。
- `command.rs` 定义 `ClientMessage`：`start_turn`、`cancel_turn`、
  `approve_tool`、`set_mode`、`shutdown`。
- `event.rs` 定义 `ServerMessage`：`turn_started`、`turn_finished` 以及带
  `seq` 的逐回合事件序列。
- `server.rs` 负责握手、派发、有序转发、背压与优雅关闭。
- `transport/line.rs` 与 `transport/sse.rs` 实现两种传输。
- `approval.rs` 与 `capability.rs` 承载审批消息与能力声明。

## 兼容承诺

该 crate 的 `lib.rs` 写明契约：消息不改字段名、不删字段、不改字段含义。新增的
可选字段是扩展机制。`close-core/src/app_server_bridge.rs` 把内核事件翻译成该
协议；`close-cli/src/app_client.rs` 消费它。

## 测试与文档

- `close-app-server/tests/` 中的集成测试覆盖分帧、两种传输、顺序与审批往返。
- 协议文档由 `close-app-server/tests/doc_coverage.rs` 读取，双向核对每个
  `type` 与 `TAGS` 条目都与代码一致。
