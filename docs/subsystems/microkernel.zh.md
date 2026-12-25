# 微内核与能力

`close-microkernel` 是 L1 层：任务、能力、IPC、调度、系统调用与一个小型平台
trait。它刻意保持很小，并且不依赖工作区中的其他 crate。

## 模块

- `close-microkernel/src/kernel/`：`Kernel`、`KernelConfig`、任务创建与生命周期。
- `close-microkernel/src/capability/`：`Capability`、`CapRights`、`CapTable`
  —— 能力是不可伪造的对象 id 加权限位图。
- `close-microkernel/src/ipc/`：任务之间有界 `Chan` 与 `Message`。
- `close-microkernel/src/scheduler/`：可运行任务上的调度策略。
- `close-microkernel/src/syscall/`：暴露给任务的系统调用面。
- `close-microkernel/src/platform/`：把宿主差异挡在核心之外的平台 trait。

## 能力流

内核创建的能力保存在任务的 `CapTable` 中。能力权限在交给其他任务时只能缩减，
不能扩张。`close-plugins` 在决定 WASM 模块可导入哪些主机函数时消费同一套
`CapRights` 位，因此能力模型只有一套词汇，而不是两套。

## 验证

- `cargo test -p close-microkernel -- --test-threads=1` 覆盖内核对象模型、通道、
  能力检查与调度行为。
- `cargo bench -p close-microkernel` 运行
  `close-microkernel/benches/kernel_bench.rs` 中的 criterion 基准；IPC 基准会断言
  没有一次发送落到通道已满的错误路径。
- 该 crate 没有平台专用依赖；宿主差异放在 `#[cfg]` 后的平台 trait 实现中。
