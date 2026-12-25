# 沙箱与审批

写入与进程工具运行在分层策略之后。默认构建在 macOS（Seatbelt）、Linux
（bwrap → Landlock）与 Windows（ACL 受限令牌）上用宿主内核沙箱约束子进程；
没有可用后端时，受限调用 fail-closed。审批卡是唯一的打断来源，不存在新的
默认确认弹窗（不变量 I1）。

## 层

1. **路径与命令策略** —— `path_policy.rs` 判断路径是否危险，`exec_policy.rs` 与
   `permission_rules.rs` 应用逐命令规则，`ast_scan.rs` 在 `python_exec` 之前
   扫描 Python 代码。
2. **风险与审批** —— `safety.rs` 持有风险分级器与 `HIGH_RISK_TABLE`。高风险
   调用在 `approval.rs` 中原地等待并由已有卡片解决；`fallback.rs` 提供确定性
   的超时回落表。
3. **内核沙箱** —— `sandbox_provider.rs` 选择平台后端链（Seatbelt / bwrap→
   Landlock / Windows ACL），`sandbox.rs` 应用当前档位（workspace / read-only /
   danger）、生成的 profile、每调用策略（`sandbox_policy.rs`）与升级
   （`sandbox_escalation.rs`）。SSH 提供者在 `sandbox_ssh.rs`；`unified_exec.rs`
   只在 Unix 的可选 `platform-native` 特性下使用真 PTY。
4. **限制** —— `tool_gate.rs` 限制并发工具数；`tool_timeout.rs` 限制单次调用，
   `process_registry.rs` 登记子进程，使硬取消能够到达它们。

## CLI

```bash
close sandbox show
close sandbox check -- <command...>
```

`show` 打印当前档位、能力、后端、执行级别与生成的 profile；`check` 让一条命令
经过沙箱并报告 ALLOWED 或 DENIED。

## 测试与门禁

- `close-core/tests/v32_sandbox_kernel.rs` 与 `v32_permissions.rs` 在默认构建下
  验证内核后端链、预设与项目信任。
- `close-core/tests/sandbox_cases.rs` 与 `sandbox_tools.rs` 验证策略与可选的
  `--features platform-native` PTY 路径。
- `close-core/tests/v306_approval_fallback.rs` 证明超时回落表。
- `scripts/platform-audit.py` 强制平台 API 带 `#[cfg]` 守卫，
  `scripts/doc-claims.py` 检查文档与默认特性集一致。
