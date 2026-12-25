# Sandbox and approval

Write and process tools run behind a layered policy. The default build confines
child processes with the host kernel sandbox on macOS (Seatbelt), Linux
(bwrap → Landlock) and Windows (ACL restricted token); when no backend is
usable, confined calls fail closed. Approval cards are the only interruption,
and there is no new default confirmation dialog (invariant I1).

## Layers

1. **Path and command policy** — `path_policy.rs` decides whether a path is
   dangerous, `exec_policy.rs` and `permission_rules.rs` apply per-command
   rules, and `ast_scan.rs` scans Python code before `python_exec`.
2. **Risk and approval** — `safety.rs` holds the risk classifier and the
   `HIGH_RISK_TABLE`. A high-risk call waits in place in `approval.rs` and is
   resolved by the existing card; `fallback.rs` supplies the deterministic
   timeout table.
3. **Kernel sandbox** — `sandbox_provider.rs` selects the platform chain
   (Seatbelt / bwrap→Landlock / Windows ACL) and `sandbox.rs` applies the active
   tier (workspace / read-only / danger), generated profile, per-call policy
   (`sandbox_policy.rs`) and escalation (`sandbox_escalation.rs`). The SSH
   provider lives in `sandbox_ssh.rs`; `unified_exec.rs` uses a real PTY only
   behind the optional `platform-native` feature on Unix.
4. **Limits** — `tool_gate.rs` caps concurrently running tools;
   `tool_timeout.rs` caps a single call and `process_registry.rs` tracks child
   processes so a hard cancel can reach them.

## CLI

```bash
close sandbox show
close sandbox check -- <command...>
```

`show` prints the active tier, capability, runner, enforcement and generated
profile; `check` runs one command through the sandbox and reports ALLOWED or
DENIED.

## Tests and gates

- `close-core/tests/v32_sandbox_kernel.rs` and `v32_permissions.rs` exercise
  the default-build kernel chain, presets and project trust.
- `close-core/tests/sandbox_cases.rs` and `sandbox_tools.rs` exercise the
  policy and the optional `--features platform-native` PTY path.
- `close-core/tests/v306_approval_fallback.rs` proves the timeout table.
- `scripts/platform-audit.py` enforces `#[cfg]` guards on platform APIs and
  `scripts/doc-claims.py` checks that documentation matches the default feature
  set.
