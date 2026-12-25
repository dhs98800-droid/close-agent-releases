# Security model

Close Agent runs on the user's machine and is expected to touch files and
spawn processes. Safety is therefore layered: policy decisions, approval cards,
pre-write journaling, a default kernel sandbox, and an outbound network
policy. This page describes what each layer does today and how to report a
problem.

## Trust boundaries

- **Local only by default.** The GUI server binds to loopback and every asset
  is embedded in the binary. API routes require the per-session token except the
  public static assets listed by `embedded_asset`.
- **Provider keys** live in the OS keychain through `close-core/src/secrets.rs`;
  they are never written to `config.toml`. API responses mask them in `dto.rs`.
- **Workspace scope.** File tools resolve paths through
  `close-core/src/path_policy.rs`; the workspace root is the boundary.
- **Plugins** are WASM modules loaded by `close-plugins/src/host.rs` through
  the ABI in `close-abi/src/lib.rs`, with capability-gated host functions and
  ed25519 signatures checked by `close-plugins/src/sign.rs`.

## Local-only scope

Close Agent has no user accounts, no remote storage or sync, and no remote extension store. Model calls go only to the endpoint the user configures through the generic OpenAI-compatible, Anthropic or Gemini wire; there is no provider-exclusive remote channel. Plugins, skills and MCP servers are installed and configured locally.

## Risk classification and approval

`close-core/src/safety/` classifies calls into risk classes; high-risk calls
wait in place inside `close-core/src/approval.rs` for an explicit allow/deny
decision. `close-core/src/fallback.rs` is the deterministic timeout table: a
judge timeout falls back to that table and never creates a new dialog. There is
no new default confirmation dialog (invariant I1); the approval surface is the
existing one, and its state machine is `intercept.rs` + `confirm.rs`.

## Sandbox layers

The default build compiles the kernel sandbox chain on all three desktop
platforms: macOS Seatbelt (`sandbox_seatbelt.rs`), Linux bwrap→Landlock
(`sandbox_provider.rs`, `sandbox_landlock.rs`) and Windows ACL restricted
token (`sandbox_windows.rs` + `close-sandbox-runner`). `sandbox::capability()`
reports `kernel` only when the host probe succeeds, and confined calls fail
closed when no backend is usable; `platform-native` only gates the optional PTY
backend in `unified_exec.rs`. `close sandbox show` prints the active tier,
capability, runner and enforcement; `close sandbox check` runs one command
through it and reports ALLOWED/DENIED. Permission presets (`close permission`),
per-session `ask`/`never` policy and project trust (`close trust`) are enforced
on the same path. `scripts/platform-audit.py` refuses unguarded platform APIs,
and `scripts/doc-claims.py` keeps documentation honest about the default feature
set.

## Journal and undo

Every write is pre-imaged in `close-core/src/journal/` before it lands, and
deletes go to `<data>/close_trash/<task>/` (invariant I2). Rollback restores
files and is covered by crash and concurrency tests
(`close-core/tests/journal_isolation.rs`, `journal_midcommit_kill.rs`).

## Outbound network policy

`close-core/src/net.rs` defines egress tiers. The default `log` tier refuses
private networks and link-local metadata endpoints for tool egress and records one
line per request; `strict` allows only the configured allowlist plus model
`base_url` hosts. The GUI exposes the tier in Settings → Safety.

## Reporting a vulnerability

Send a private report with the affected version (`close --version`), platform,
configuration and a minimal reproduction. Do not include real API keys, keychain
material or third-party private data. Until a fix ships, avoid sharing exploit
details in public issues or pull requests.
