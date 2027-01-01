# Kernel-level sandbox, approvals and permission presets (v3.2, aligned with reference 0.3.0-rc.2)

This page is the item-by-item comparison record of v3.2 against the three subsystems of `agent-runtime` (reference, commit `5cbf6b8d61`): sandbox / approval / permission presets, and it is also
the statement of record for `close sandbox`, `close permission`, `close trust`, `/api/sandbox/status` and the settings page panels.

## 1. The three platform kernel backends in the default build

| Platform | Backend chain | Mechanism | Enforcement level |
|---|---|---|---|
| macOS | `seatbelt` | The default build compiles `sandbox_seatbelt.rs`, generates and self-validates SBPL, and wraps the child process with `/usr/bin/sandbox-exec -p <profile> -- <argv>` | `full` (after probing succeeds) |
| Linux | `bwrap` -> `landlock` | First probes `bwrap` capabilities (`--ro-bind / /` etc. mount profile); on failure falls back to Landlock, which in the child's `pre_exec` calls `landlock_create_ruleset/add_rule/restrict_self` | bwrap `full`; Landlock ABI >= 3 `full`, ABI 1-2 `partial` |
| Windows | `windows-acl` | `close-sandbox-runner` (`close-core/src/bin/close-sandbox-runner.rs`) wraps the child process with a `WRITE_RESTRICTED` restricted token + capability SID (`S-1-4-x-y`) + `icacls` ACE + Low integrity + default DACL grants | `partial` (hard links / reads unrestricted / AppContainer ACL boundary) |
| Others | no chain | probing fails -> fail-closed | -- |

- No default-off platform feature: `platform-native` is kept only for the optional PTY of `unified_exec`; `libc` is an ordinary cross-platform dependency,
  and every `libc::` / `std::os::*` call sits inside `cfg(unix)` / `cfg(target_os)` branches (`scripts/platform-audit.py` 0 unguarded).
- Platform differences exist only in `cfg(target_os)` branches and runtime probing; the selection logic in `sandbox_provider.rs` can run the three-platform logic on any host using `TestHooks`.
- **Honest labeling**: `sandbox::capability()` returns `kernel` only when probing succeeds; `close sandbox show`,
  `close sandbox show --json`, `GET /api/sandbox/status`, `SettingsView` and the settings page panels show
  `capability` / `runner` / `enforcement` (`full` / `partial`) and the degradation notes.
- **fail-closed**: when no backend is available `sandbox::command` returns `SANDBOX_UNAVAILABLE`, and the command will not run without a sandbox;
  `danger` remains the explicit opt-out. A runtime runner failure is classified as `RunnerFailure` by structured rules (exit-code gate + fatal line signature + exact exclusion of informational lines),
  attributed separately from kernel denials (each backend's own stderr dialect).

## 2. reference source -> Close implementation comparison

| reference source (path:line) | Content | Close implementation | Tests |
|---|---|---|---|
| `docs/subsystems/sandbox.md` | mode / enforcement level / per-call policy / denial attribution / error codes / fail-closed | `close-core/src/sandbox_provider.rs`, `sandbox_policy.rs` | `sandbox_provider::tests::*`, `sandbox_policy::tests::*` |
| `packages/sandbox/sandbox/src/index.ts:40-149` | `SandboxMode` / `SandboxPolicy` / `Enforcement` / `RunnerFailureRule` / `ConfinedArgv` | `sandbox_provider::{RunnerKind, Enforcement, RunnerFailureRule, ConfinedArgv}`, `sandbox::ExecutionReport` | `sandbox_provider::tests::attribution_prefers_runner_failure_over_denial` |
| `packages/sandbox/sandbox/src/index.ts:157-209` | `SANDBOX_UNAVAILABLE` / `SANDBOX_PREPARATION_FAILED` / `SANDBOX_INVALID_TEMP_ROOT` | `sandbox_provider::SandboxError` (+ `SANDBOX_INVALID_ROOT`) | `simulated_linux_chain_fails_closed_when_both_rungs_are_unusable` etc. |
| `packages/sandbox/sandbox/src/roots.ts:36-105` | extra writable root validation (exists / directory / not a symlink), canonical, read-only is empty | `sandbox_provider::{validate_additional_root, workspace_writable_roots, writable_roots}` | `missing_nondirectory_and_symlink_extra_roots_are_rejected`, `read_only_policy_grants_no_writable_roots` |
| `packages/sandbox/sandbox/src/diagnostics.ts:33-100` | runner spawn failure, runner failure classification, denial signature matching | `sandbox_provider::{is_runner_spawn_failure, classify_runner_failure, matches_denial_signature, attribute_run}`; `sandbox::{attribute_last, hint}` | `runner_failure_classification_is_exit_gated_and_line_exact`, `denial_matching_requires_nonzero_exit` |
| `packages/sandbox/sandbox/src/escalation.ts:33-279` | escalation ladder, argument pairing, denial/hint markers, `approveEscalation` | `close-core/src/sandbox_escalation.rs`; the `sandbox_permissions` + `justification` wiring of `run_shell` | `sandbox_escalation::tests::*` (8 items) + run_shell escalation wiring |
| `packages/sandbox/sandbox/src/remote-policy.ts:31-40` | remote policy: mode unchanged, root swapped for the remote directory, local extra roots and session id dropped | `sandbox_policy::remote_sandbox_policy` | `remote_policy_keeps_mode_and_swaps_root_only` |
| `packages/sandbox/sandbox-policy/src/index.ts:52-291`; `session-mode.ts:41-55` | per-call policy resolution (explicit > session > default), root validation, runtime root registration, session override events | `close-core/src/sandbox_policy.rs` (`resolve`, `WritableRootGrant`, `set_session_mode`, `CallContextGuard`); `Policy::current()` resolves through it; `agent::run_tool` installs the call context | `sandbox_policy::tests::*` (10 items), `Policy::current` integration |
| `packages/sandbox/sandbox-local/src/index.ts:179-261, 344-386, 570-618` | platform chain, static enforcement level, denial dialects, failure rules, `confine`/`describe`, probe arbitration | `close-core/src/sandbox_provider.rs` (`platform_chain`, `static_enforcement`, `denial_signatures`, `runner_failure_rules`, `select_from_chain`, `confine_argv`, `describe_backend`, `host_kernel_available`) | `platform_chains_match_reference`, `a_sole_candidate_is_selected_without_probing`, `multi_rung_chain_probes_in_preference_order`, `simulated_*` |
| `packages/sandbox/sandbox-local/src/profiles.ts:17-47`; `packages/util/bwrap/src/index.ts:18-55` | Landlock grant plan; Seatbelt SBPL; bwrap arguments and signatures | `close-core/src/sandbox_landlock.rs` (`plan_for`, `PreparedLandlock` pre_exec); `sandbox_provider::bwrap_profile_args`; `sandbox_seatbelt` | `plan_grants_dev_null_and_tmp_and_workspace_under_workspace_write`, `simulated_linux_chain_uses_bwrap_first`, `sandbox::tests::*` (macOS profile) |
| `packages/sandbox/sandbox-windows-acl/src/{workspace-sid.ts:35-54, path-boundary.ts:24-50, runner.ts:76-208, token.ts:216-243}` | workspace / temp directory SID, temp out-of-bounds refusal, runner argv contract and 127 failure signature, restricted token restricting-SID list | `close-core/src/sandbox_windows.rs` (SID derivation, boundaries, `parse_runner_args`, `restricting_components`, Win32 `CreateRestrictedToken/CreateProcessAsUserW` + `icacls` runtime probing); `close-core/src/bin/close-sandbox-runner.rs` | `sandbox_windows::tests::*` (8 items) + `simulated_windows_chain_reports_partial_and_builds_runner_contract` |
| `packages/ssh/sandbox-ssh/src/index.ts:7-47` | strict facts schema, remote error -> `SANDBOX_UNAVAILABLE`, `describe` cache | `close-core/src/sandbox_ssh.rs` (`parse_response`, `remote_handler_response`, `SshSandboxProvider`, `OpenSshTransport`); CLI `close sandbox ssh` / hidden helper `__remote-sandbox` | `sandbox_ssh::tests::*` (10 items) + CLI integration |
| `packages/interaction/user-approval/src/index.ts:57-82, 118-123, 243-334` | `ask`/`never` policy, `approval/policy` event, `approval/asked`+`approval/decided` audit pair, closed outcome | `close-core/src/permissions.rs` (`ApprovalPolicy`, `set_approval_policy`, `approval_policy_for`, `audit_approval_asked/decided`, `outcome_name`); card-path wiring in `intercept::decide`; `close-core/src/audit.rs` | `permissions::tests::approval_never_*`, `approval_audit_pair_uses_closed_outcomes`, `audit::tests::*` |
| `packages/interaction/permission-presets/src/index.ts:65-575` | preset table, reserved names, projection, catalog/current/optionOf/set, denial audit | `close-core/src/permissions.rs` (`default_preset_table`, `validate_preset_table`, `catalog`, `derive_preset`, `resolve_effective`, `set_preset`, `current_for_session`) | `permissions::tests::*` (9 items) |
| Project trust (a Close extension, aligned with the App Server permission matrix) | untrusted / trusted x preset matrix and downgrade notice | `close-core/src/project_trust.rs`, `permissions::resolve_effective`, `sandbox_status.rs` | `project_trust::tests::*`, `untrusted_trust_matrix_downgrades_danger_with_notice`, `status_exposes_trust_matrix_and_preset_catalog` |

## 3. Configuration and interface statements

- `[tools]` gains: `approval_policy = "ask" | "never"`, `[[tools.permission_presets]]` (empty table = the built-in
  `read-only` / `workspace-write` / `danger-full-access`; `custom` / `auto` are reserved names and error on load),
  `default_preset = "..."`, `sandbox_writable_roots = ["/abs/dir", ...]`.
- CLI: `close sandbox show [--json]`, `close sandbox check --cmd ... [--json]`,
  `close sandbox ssh --host H --dir /abs/remote --cmd '...'`, `close permission show|catalog|use <preset>`,
  `close trust list|show|set|clear`.
- GUI: `GET /api/sandbox/status` (capability / backend / enforcement level / trust / preset matrix), `GET /api/permissions/presets`,
  `POST /api/permissions/preset`, `POST /api/permissions/approval`, `GET/POST /api/project/trust`;
  the settings page gains a separate script `close-gui/web/permission-panel.js` (does not consume the existing 4000-line frontend slice).
- Audit (`<data_root>/audit.log`, one JSON event per line, secret-redacted): `approval/asked`, `approval/decided`,
  `approval/policy`, `permission/preset`, `sandbox/mode`, `sandbox/escalation`, `project/trust`.

## 4. Verification commands

```bash
CARGO_TARGET_DIR=<existing target> CARGO_BUILD_JOBS=2 cargo test -p close-core --lib -- --test-threads=1 sandbox
CARGO_TARGET_DIR=<existing target> CARGO_BUILD_JOBS=2 cargo test -p close-core --test v32_sandbox_kernel -- --test-threads=1
CARGO_TARGET_DIR=<existing target> CARGO_BUILD_JOBS=2 cargo test -p close-core --test v32_permissions -- --test-threads=1
CARGO_TARGET_DIR=<existing target> CARGO_BUILD_JOBS=2 cargo test -p close-core --test sandbox_cases --test sandbox_tools -- --test-threads=1
close sandbox show --json
close permission show --json
python3 scripts/doc-claims.py .
python3 scripts/platform-audit.py .
```
