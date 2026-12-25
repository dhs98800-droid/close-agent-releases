# Microkernel and capabilities

`close-microkernel` is the L1 layer: tasks, capabilities, IPC, scheduling,
syscalls and a small platform trait. It is deliberately small and has no
dependency on the rest of the workspace.

## Modules

- `close-microkernel/src/kernel/`: `Kernel`, `KernelConfig`, task creation and
  lifecycle.
- `close-microkernel/src/capability/`: `Capability`, `CapRights`, `CapTable`
  — a capability is an unforgeable object id plus a rights bitmap.
- `close-microkernel/src/ipc/`: bounded `Chan` and `Message` used between tasks.
- `close-microkernel/src/scheduler/`: scheduling policy over runnable tasks.
- `close-microkernel/src/syscall/`: the syscall surface exposed to tasks.
- `close-microkernel/src/platform/`: the platform trait that keeps host
  differences out of the core.

## Capability flow

Capabilities created by the kernel are held in a task's `CapTable`. A
capability right can be reduced when handed to another task, never expanded.
`close-plugins` consumes the same `CapRights` bits when deciding which host
functions a WASM module may import, so the capability model is one vocabulary
rather than two.

## Verification

- `cargo test -p close-microkernel -- --test-threads=1` covers the kernel
  object model, channels, capability checks and scheduler behaviour.
- `cargo bench -p close-microkernel` runs the criterion benches in
  `close-microkernel/benches/kernel_bench.rs`; the IPC bench asserts that no
  send falls onto the full-channel error path.
- The crate has no platform-specific dependency; host differences belong in the
  platform trait implementation behind `#[cfg]`.
