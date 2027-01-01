# close-microkernel -- L1 microkernel (owns "IPC, capabilities, scheduling, syscalls")

Mechanism only, no business logic: route messages, manage the capability table, schedule tasks. Business logic lives in `close-core` and plugins.

> Parent guide: `../AGENT_ATLAS.md`

## Submodules

| Directory | Content |
|---|---|
| `src/ipc/` | `Chan` (MPSC SegQueue, zero-copy `Message`), `IpcRouter` (`ChanId -> Arc<Chan>`), CAS `pending` counter prevents check-then-push races |
| `src/capability/` | `CapRights` bitmap, `CapTable`, `downgrade()` cannot escalate, `delegate()` transfers with reduced rights |
| `src/scheduler/` | 5 priority queues + worker threads; Ready -> Running -> Exited |
| `src/syscall/` | 12 syscalls: cap create/destroy/delegate, chan create/send/recv, task spawn/exit, mem map/unmap, time, log |
| `src/platform/` | `Platform` trait: fs / process / network / time / crypto / random (child handle tracking so kill/wait are no longer no-ops, DNS uses real resolution) |
| `benches/` | Performance benchmarks |
| `src/service.rs` | Typed service registry (`ServiceKey<T>`, provider, generation, replaceable/removable) |
| `src/events.rs` | Typed event bus (emit / bail / serial / waterfall, disposable subscriptions) |
| `src/effect.rs` | Reversible effect scope (LIFO disposal, early release of a single effect, panic isolation) |
| `src/plugin.rs` | Plugin lifecycle host (Pending/Loading/Active/Failed/Unmounting, dependency order, replace/reload, failure rollback, snapshot/history) |
| `src/contracts.rs` | Six replaceable service contracts: provider / tools / sandbox / mcp / storage / approval (plus the plugins list) |

The service layer mirrors the reference Cordis (`vendor/cordis/src/fiber.ts`, `events.ts`, `service.ts`,
`registry.ts`): each plugin is an effect scope, and `provide` / `on_*` are automatically revoked on unmount
in LIFO order; replacing a service reloads every active consumer; `mount_all` first sorts the
dependency graph and rolls back already-mounted plugins on failure.

## Notes

- The L1 / L2 boundary is kept on purpose, so it can move to a process boundary later without breaking the build.
- The capability model is currently consumed at runtime by `close-plugins`; the other crates are still in the same process.

```bash
cargo test -p close-microkernel
```
