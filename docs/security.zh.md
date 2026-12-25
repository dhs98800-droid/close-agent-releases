# 安全模型

Close Agent 运行在用户自己的机器上，并且会读写文件、启动进程。因此安全分为
多层：策略判定、审批卡、写前记账、默认启用的内核沙箱，以及出站网络策略。
本页说明每一层今天实际做什么，以及如何报告问题。

## 信任边界

- **默认只在本机。** GUI 服务只监听回环地址，所有静态资产都内嵌在二进制中。
  除 `embedded_asset` 登记的公开静态资产外，API 路由都需要会话令牌。
- **模型 Key** 通过 `close-core/src/secrets.rs` 存入操作系统钥匙串，绝不写进
  `config.toml`。API 响应在 `dto.rs` 中对 Key 做掩码。
- **工作区范围。** 文件工具通过 `close-core/src/path_policy.rs` 解析路径；工作区
  根目录就是边界。
- **插件**是 `close-plugins/src/host.rs` 通过 `close-abi/src/lib.rs` 中的 ABI
  加载的 WASM 模块，主机函数受能力位闸控，签名由 `close-plugins/src/sign.rs`
  做 ed25519 校验。

## 仅本地范围

Close Agent 没有用户账号体系，没有远程存储或同步，也没有远程扩展商店。模型请求只发往用户通过通用 OpenAI 兼容、Anthropic 或 Gemini 协议配置的端点；不存在任何厂商专属远程通道。插件、技能与 MCP 服务都在本地安装和配置。

## 风险分级与审批

`close-core/src/safety/` 对调用做风险分级；高风险调用在
`close-core/src/approval.rs` 中原地等待明确的允许/拒绝决定。
`close-core/src/fallback.rs` 是确定性的超时回落表：判定器超时只会走回落表，
不会创建新的弹窗。不存在新的默认确认弹窗（不变量 I1）；审批界面是已有的那一套，
状态机由 `intercept.rs` + `confirm.rs` 维护。

## 沙箱层

默认构建在三平台编译内核沙箱后端链：macOS Seatbelt（`sandbox_seatbelt.rs`）、
Linux bwrap→Landlock（`sandbox_provider.rs`、`sandbox_landlock.rs`）与
Windows ACL 受限令牌（`sandbox_windows.rs` + `close-sandbox-runner`）。
`sandbox::capability()` 仅在宿主探测成功时返回 `kernel`，没有可用后端时受限调用
fail-closed；`platform-native` 只控制 `unified_exec.rs` 的可选 PTY 后端。
`close sandbox show` 打印当前档位、能力、后端与执行级别；`close sandbox check`
让一条命令经过沙箱并报告 ALLOWED/DENIED。权限预设（`close permission`）、
每会话 `ask`/`never` 策略与项目信任（`close trust`）都走同一条路径。
`scripts/platform-audit.py` 拒绝未加 cfg 守卫的平台 API，
`scripts/doc-claims.py` 则保证文档不会谎报默认特性集。

## 记账与撤销

每次写入落盘前都会在 `close-core/src/journal/` 中预存快照，删除进入
`<data>/close_trash/<task>/`（不变量 I2）。回滚能恢复文件，并由崩溃与并发测试
覆盖（`close-core/tests/journal_isolation.rs`、`journal_midcommit_kill.rs`）。

## 出站网络策略

`close-core/src/net.rs` 定义出站档位。默认的 `log` 档会拒绝工具访问私网与链路
本地元数据地址，并为每次请求记录一行；`strict` 档只允许配置的白名单加上模型的
`base_url` 主机。GUI 在“设置 → 安全”中暴露该档位。

## 报告漏洞

请私下报告，附上受影响版本（`close --version`）、平台、配置与最小复现。不要
包含真实 API Key、钥匙串材料或第三方私有数据。在修复发布之前，不要在公开
issue 或 pull request 中分享利用细节。
