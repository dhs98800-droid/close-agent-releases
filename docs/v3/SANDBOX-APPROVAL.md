# 内核级沙箱、审批与权限预设（v3.2，对齐 reference 0.3.0-rc.2）

本页是 v3.2 对 `agent-runtime`（reference，commit `5cbf6b8d61`）沙箱 / 审批 / 权限预设三个子系统的逐项对照记录，也是
`close sandbox`、`close permission`、`close trust`、`/api/sandbox/status` 与设置页面板的口径来源。

## 1. 默认构建的三平台内核后端

| 平台 | 后端链 | 机制 | 执行级别 |
|---|---|---|---|
| macOS | `seatbelt` | 默认构建编译 `sandbox_seatbelt.rs`，生成并自校验 SBPL，`/usr/bin/sandbox-exec -p <profile> -- <argv>` 包裹子进程 | `full`（探测通过后） |
| Linux | `bwrap` → `landlock` | 先功能探测 `bwrap`（`--ro-bind / /` 等 mount profile）；失败回退 Landlock，在子进程 `pre_exec` 里 `landlock_create_ruleset/add_rule/restrict_self` | bwrap `full`；Landlock ABI ≥3 `full`，ABI 1–2 `partial` |
| Windows | `windows-acl` | `close-sandbox-runner`（`close-core/src/bin/close-sandbox-runner.rs`）用 `WRITE_RESTRICTED` 受限令牌 + 能力 SID（`S-1-4-x-y`）+ `icacls` ACE + Low 完整性 + 默认 DACL 授权包裹子进程 | `partial`（硬链接 / 读不受限 / AppContainer ACL 边界） |
| 其它 | 无链 | 探测失败 → fail-closed | — |

- 没有默认关闭的平台 feature：`platform-native` 只保留给 `unified_exec` 的可选 PTY；`libc` 是普通跨平台依赖，
  所有 `libc::` / `std::os::*` 调用都在 `cfg(unix)` / `cfg(target_os)` 分支内（`scripts/platform-audit.py` 0 未守卫）。
- 平台差异只在 `cfg(target_os)` 分支与运行时探测；`sandbox_provider.rs` 的选择逻辑可在任意宿主上用 `TestHooks` 跑三平台逻辑。
- **诚实标注**：`sandbox::capability()` 仅在探测成功时返回 `kernel`；`close sandbox show`、
  `close sandbox show --json`、`GET /api/sandbox/status`、`SettingsView` 与设置页面板显示
  `capability` / `runner` / `enforcement`（`full` / `partial`）与降级说明。
- **fail-closed**：无可用后端时 `sandbox::command` 返回 `SANDBOX_UNAVAILABLE`，命令不会无沙箱运行；
  `danger` 仍是显式退出项。运行期 runner 失败按结构化规则（退出码门 + 致命行签名 + 信息行精确排除）归类为
  `RunnerFailure`，与内核拒绝（各后端自己的 stderr 方言）分开归属。

## 2. reference 源码 → Close 实现对照

| reference 源（路径:行） | 内容 | Close 实现 | 测试 |
|---|---|---|---|
| `docs/subsystems/sandbox.md` | 模式/执行级别/每调用策略/拒绝归属/错误码/fail-closed | `close-core/src/sandbox_provider.rs`、`sandbox_policy.rs` | `sandbox_provider::tests::*`、`sandbox_policy::tests::*` |
| `packages/sandbox/sandbox/src/index.ts:40-149` | `SandboxMode` / `SandboxPolicy` / `Enforcement` / `RunnerFailureRule` / `ConfinedArgv` | `sandbox_provider::{RunnerKind, Enforcement, RunnerFailureRule, ConfinedArgv}`、`sandbox::ExecutionReport` | `sandbox_provider::tests::attribution_prefers_runner_failure_over_denial` |
| `packages/sandbox/sandbox/src/index.ts:157-209` | `SANDBOX_UNAVAILABLE` / `SANDBOX_PREPARATION_FAILED` / `SANDBOX_INVALID_TEMP_ROOT` | `sandbox_provider::SandboxError`（+ `SANDBOX_INVALID_ROOT`） | `simulated_linux_chain_fails_closed_when_both_rungs_are_unusable` 等 |
| `packages/sandbox/sandbox/src/roots.ts:36-105` | 额外可写根校验（存在/目录/非符号链接）、canonical、read-only 为空 | `sandbox_provider::{validate_additional_root, workspace_writable_roots, writable_roots}` | `missing_nondirectory_and_symlink_extra_roots_are_rejected`、`read_only_policy_grants_no_writable_roots` |
| `packages/sandbox/sandbox/src/diagnostics.ts:33-100` | runner 启动失败、runner 失败分类、拒绝签名匹配 | `sandbox_provider::{is_runner_spawn_failure, classify_runner_failure, matches_denial_signature, attribute_run}`；`sandbox::{attribute_last, hint}` | `runner_failure_classification_is_exit_gated_and_line_exact`、`denial_matching_requires_nonzero_exit` |
| `packages/sandbox/sandbox/src/escalation.ts:33-279` | 升级阶梯、参数配对、拒绝/提示标记、`approveEscalation` | `close-core/src/sandbox_escalation.rs`；`run_shell` 的 `sandbox_permissions` + `justification` 接线 | `sandbox_escalation::tests::*`（8 项）+ run_shell 升级接线 |
| `packages/sandbox/sandbox/src/remote-policy.ts:31-40` | 远程策略：模式不变、根换成远端目录、丢弃本地额外根与会话 id | `sandbox_policy::remote_sandbox_policy` | `remote_policy_keeps_mode_and_swaps_root_only` |
| `packages/sandbox/sandbox-policy/src/index.ts:52-291`；`session-mode.ts:41-55` | 每调用策略解析（显式 > 会话 > 默认）、根校验、运行时根注册、会话覆盖事件 | `close-core/src/sandbox_policy.rs`（`resolve`、`WritableRootGrant`、`set_session_mode`、`CallContextGuard`）；`Policy::current()` 经它解析；`agent::run_tool` 安装调用上下文 | `sandbox_policy::tests::*`（10 项）、`Policy::current` 集成 |
| `packages/sandbox/sandbox-local/src/index.ts:179-261, 344-386, 570-618` | 平台链、静态执行级别、拒绝方言、失败规则、`confine`/`describe`、探测仲裁 | `close-core/src/sandbox_provider.rs`（`platform_chain`、`static_enforcement`、`denial_signatures`、`runner_failure_rules`、`select_from_chain`、`confine_argv`、`describe_backend`、`host_kernel_available`） | `platform_chains_match_reference`、`a_sole_candidate_is_selected_without_probing`、`multi_rung_chain_probes_in_preference_order`、`simulated_*` |
| `packages/sandbox/sandbox-local/src/profiles.ts:17-47`；`packages/util/bwrap/src/index.ts:18-55` | Landlock 授权计划；Seatbelt SBPL；bwrap 参数与签名 | `close-core/src/sandbox_landlock.rs`（`plan_for`、`PreparedLandlock` pre_exec）；`sandbox_provider::bwrap_profile_args`；`sandbox_seatbelt` | `plan_grants_dev_null_and_tmp_and_workspace_under_workspace_write`、`simulated_linux_chain_uses_bwrap_first`、`sandbox::tests::*`（macOS profile） |
| `packages/sandbox/sandbox-windows-acl/src/{workspace-sid.ts:35-54, path-boundary.ts:24-50, runner.ts:76-208, token.ts:216-243}` | 工作区/临时目录 SID、temp 越界拒绝、runner argv 合同与 127 失败签名、受限令牌 restricting-SID 列表 | `close-core/src/sandbox_windows.rs`（SID 派生、边界、`parse_runner_args`、`restricting_components`、Win32 `CreateRestrictedToken/CreateProcessAsUserW` + `icacls` 运行时探测）；`close-core/src/bin/close-sandbox-runner.rs` | `sandbox_windows::tests::*`（8 项）+ `simulated_windows_chain_reports_partial_and_builds_runner_contract` |
| `packages/ssh/sandbox-ssh/src/index.ts:7-47` | 严格 facts schema、远程错误 → `SANDBOX_UNAVAILABLE`、`describe` 缓存 | `close-core/src/sandbox_ssh.rs`（`parse_response`、`remote_handler_response`、`SshSandboxProvider`、`OpenSshTransport`）；CLI `close sandbox ssh` / 隐藏助手 `__remote-sandbox` | `sandbox_ssh::tests::*`（10 项）+ CLI 集成 |
| `packages/interaction/user-approval/src/index.ts:57-82, 118-123, 243-334` | `ask`/`never` 策略、`approval/policy` 事件、`approval/asked`+`approval/decided` 审计对、closed outcome | `close-core/src/permissions.rs`（`ApprovalPolicy`、`set_approval_policy`、`approval_policy_for`、`audit_approval_asked/decided`、`outcome_name`）；`intercept::decide` 卡片路径接线；`close-core/src/audit.rs` | `permissions::tests::approval_never_*`、`approval_audit_pair_uses_closed_outcomes`、`audit::tests::*` |
| `packages/interaction/permission-presets/src/index.ts:65-575` | 预设表、保留名、投影、catalog/current/optionOf/set、拒绝审计 | `close-core/src/permissions.rs`（`default_preset_table`、`validate_preset_table`、`catalog`、`derive_preset`、`resolve_effective`、`set_preset`、`current_for_session`） | `permissions::tests::*`（9 项） |
| 项目信任（Close 扩展，对齐 App Server 权限矩阵） | 未信任 / 已信任 × 预设矩阵与降级提示 | `close-core/src/project_trust.rs`、`permissions::resolve_effective`、`sandbox_status.rs` | `project_trust::tests::*`、`untrusted_trust_matrix_downgrades_danger_with_notice`、`status_exposes_trust_matrix_and_preset_catalog` |

## 3. 配置与界面口径

- `[tools]` 新增：`approval_policy = "ask" | "never"`、`[[tools.permission_presets]]`（空表 = 内置
  `read-only` / `workspace-write` / `danger-full-access`；`custom` / `auto` 为保留名，加载即报错）、
  `default_preset = "..."`、`sandbox_writable_roots = ["/abs/dir", ...]`。
- CLI：`close sandbox show [--json]`、`close sandbox check --cmd ... [--json]`、
  `close sandbox ssh --host H --dir /abs/remote --cmd '...'`、`close permission show|catalog|use <preset>`、
  `close trust list|show|set|clear`。
- GUI：`GET /api/sandbox/status`（能力/后端/执行级别/信任/预设矩阵）、`GET /api/permissions/presets`、
  `POST /api/permissions/preset`、`POST /api/permissions/approval`、`GET/POST /api/project/trust`；
  设置页新增独立脚本 `close-gui/web/permission-panel.js`（不占用 4000 行上限的既有前端切片）。
- 审计（`<data_root>/audit.log`，一行一 JSON 事件，经过密钥脱敏）：`approval/asked`、`approval/decided`、
  `approval/policy`、`permission/preset`、`sandbox/mode`、`sandbox/escalation`、`project/trust`。

## 4. 验证命令

```bash
CARGO_TARGET_DIR=<已有 target> CARGO_BUILD_JOBS=2 cargo test -p close-core --lib -- --test-threads=1 sandbox
CARGO_TARGET_DIR=<已有 target> CARGO_BUILD_JOBS=2 cargo test -p close-core --test v32_sandbox_kernel -- --test-threads=1
CARGO_TARGET_DIR=<已有 target> CARGO_BUILD_JOBS=2 cargo test -p close-core --test v32_permissions -- --test-threads=1
CARGO_TARGET_DIR=<已有 target> CARGO_BUILD_JOBS=2 cargo test -p close-core --test sandbox_cases --test sandbox_tools -- --test-threads=1
close sandbox show --json
close permission show --json
python3 scripts/doc-claims.py .
python3 scripts/platform-audit.py .
```
