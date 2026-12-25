# 加固记录（v3.0 H1–H6）

这份文档只回答三件事：做了什么、没做什么、什么时候停。每一条都指向一个可执行的测试名，
不写「已加固」「全面防护」这类无法验证的话。

## 1 做了什么

### H1 崩溃隔离

工具 panic 不再被当成一次普通的工具结果：它被记成 crashed，终态是 `failed / tool`，
并且比模型自己的 `[DONE]` 更优先（用户 Stop 仍然最优先）。一次 panic 不再带走进程，
也不再让下一条消息发不出去。

- `close-gui/tests/v300_r8_panic.rs::a_panicking_tool_fails_the_turn_with_stage_tool_and_the_next_turn_runs`
- `close-gui/tests/v300_r8_panic.rs::production_source_has_no_panicking_lock_acquisition`（只扫生产代码，**不含** `cfg(test)`）

### H2 数据完整性

外键从「从没开过」变成每个连接都开；老库（外键关着时写的）仍能打开；启动时 `integrity_check`，
损坏的库改名隔离而不是带着坏库跑；删空之后 VACUUM 把文件缩回去。

- `close-gui/tests/v300_r8_integrity.rs::deleting_a_conversation_leaves_no_orphaned_rows`
- `close-gui/tests/v300_r8_integrity.rs::a_damaged_page_is_reported_with_the_copy_that_was_kept`

### H3 资源上限

四个出口各自有数字，不是「应该有上限」：

1. **工具输出三处截断**：进上下文 200,000 字符、进 SSE 事件流 2,000 字符、落库同一个 2,000 字符预览。
   同一个 200 MB 输出一次过三条路。
   - `close-gui/tests/v300_r9_truncation.rs::one_200mb_output_is_truncated_at_all_three_exits`
2. **数据目录总额度与清理**：journal / attachments / logs / subagents.jsonl / canvas / backups 算一个总数，
   超了按「最老 journal → 附件 → 备份」清，清完在日志和界面各说一条「清理了多少、删了什么」。
   - `close-gui/tests/v300_r9_quota.rs::the_sweep_gets_under_the_ceiling_and_says_what_it_deleted`
   - `close-gui/tests/v300_r9_quota.rs::a_directory_filled_to_one_point_two_times_the_ceiling_comes_back_under`
   - `close-gui/tests/v300_r9_quota.rs::a_journal_older_than_its_keep_window_goes_even_under_the_ceiling`
   - `close-gui/tests/v300_r9_quota.rs::the_cleanup_is_reportable_as_an_event`
3. **每回合墙钟上限**：`[tools] max_turn_secs`（默认 1800 秒），超时收尾 `failed / timeout`，已完成步骤保留。
   检查点只在「开新一步之前」，所以正在跑的工具不会被杀——它会跑完，然后回合立刻收尾。
   - `close-core/src/agent.rs::agent::tests::a_turn_that_outlives_its_wall_clock_ends_failed_timeout`
4. **全局工具并发上限**：`[tools] tool_concurrency`（默认 8）+ 排队上限 + 排队超时。
   超出上限的排队而不是失败；排队也满了就明确拒绝，理由写进这条工具结果。
   - `close-core/src/agent.rs::agent::tests::twenty_tool_calls_never_exceed_the_concurrency_ceiling`
   - `close-core/src/agent.rs::agent::tests::a_call_that_waits_too_long_says_so_in_its_result`
   - `close-core/src/tool_gate.rs` 的 6 条单元测试（上限、排队满、排队超时、0 = 关闭、只配置一次、峰值记录）

### H4 安全面

子进程不再继承本进程的凭证（`run_shell`、shell hook、MCP stdio 起子进程前统一清掉 key/token 一类变量，
无关变量不动）；`write_file` 不再能沿 symlink 逃出工作区；`fetch_page` 只走 http(s)，
挡掉云元数据地址，localhost 仍放行（本地页面验收是产品功能）。

- `close-core/tests/v300_r8_env_scrub.rs::a_spawned_process_does_not_see_the_api_key`
- `close-core/tests/v300_r8_security.rs::a_symlink_that_escapes_the_workspace_is_refused`
- `close-core/tests/v300_r8_security.rs::a_page_fetch_may_not_leave_http_and_may_not_touch_cloud_metadata`

### H5 重试

认证拒绝（401/403）只发一次；5xx / 超时按 `max_retries` 有限次退避重试，间隔递增。
两个方向都有断言，不是只测「会重试」。

- `close-core/tests/v300_r8_retry.rs::an_auth_refusal_is_sent_exactly_once`
- `close-core/tests/v300_r8_retry.rs::a_server_error_is_retried_max_retries_plus_one_with_growing_waits`

### H6 可观测

日志每次写都检查 8 MB 并在超限时轮转，只保留一代（总量封顶 16 MB，`CLOSE_LOG_DIR` 可改位置）；
失败回合的日志是一条 error 级、带 stage 的行，不再只有「回合结束了」。

- `close-gui/tests/v300_r8_log_rotation.rs::the_log_rotates_at_the_limit_and_keeps_one_previous_file`

### H7 出站网络策略与密钥库（v3.0 R13）

**出站三档**（`[net] mode`）：`net.rs` 一处判定，进程内所有客户端都从这里构建，重定向每一跳复判。

- `strict` 拒绝非白名单 host，错误串带 host 与要加的那行配置：`close-core/tests/v300_r13_net_policy.rs::strict_refuses_a_host_that_is_not_allowed_and_says_how_to_allow_it`
- 白名单 host 经真实 HTTP 桩通过：`...::strict_allows_a_whitelisted_host_through_a_real_http_stub`
- 302 跳到白名单外被拒（第二跳不开连接，桩只收到一次）：`...::a_redirect_to_a_host_outside_the_allow_list_is_refused_at_the_hop`
- `log` 档放行并留一行记录（query 不进日志）：`...::log_mode_lets_the_request_through_and_writes_one_egress_line`
- `off` 档仍拒云元数据：`...::off_mode_still_refuses_the_cloud_metadata_address`

**这条策略的边界（必须原样读）**：它只管**本进程**发出的请求——模型、`fetch_page`、`web_search`、
浏览器工具交给它的 URL、图片生成、自动更新、MCP 的 HTTP/SSE 传输、嵌入工作区的取页。
`run_shell` 起的子进程、hook 脚本、MCP 子进程自己的 HTTP 客户端、插件的 socket **不走这里**，
不受这三档约束。设置页把同一句话从 `net::EGRESS_LIMITS` 渲染出来，所以界面不会说得比代码强。

**密钥库**：provider key 迁进系统钥匙串（`keyring` crate：Keychain / Credential Manager /
Secret Service），`config.toml` 只留 `api_key_ref = "keyring:<id>"`。

- 迁移前备份 `config.toml.bak-<ts>`，只改那一行，注释保留：`close-core/src/secrets.rs::tests::a_plaintext_key_is_moved_and_the_value_disappears_from_the_file`
- 保存路径统一封装（`Config::save`），所以设置页/配置/CLI 写进去的 key 也不落盘：`close-core/tests/v300_r13_keyring.rs::saving_a_config_with_a_plaintext_key_puts_it_in_the_keychain_and_leaves_a_reference`
- 钥匙串条目丢失是明确错误（点名 ref、指向设置页），不是「无 key」：`...::a_deleted_keyring_entry_is_a_loud_error_not_a_silent_no_key`
- 迁移与报告只出现 ref，不出现值：`...::the_whole_migration_path_never_prints_the_key`
- 没有 Secret Service 的机器（headless Linux）写不进钥匙串时：保存仍成功，但键留在文件中并**记 error**：`...::a_keychain_that_refuses_the_write_leaves_the_plaintext_and_says_so`

**这条也有一句边界**：钥匙串保护的是「文件里没有明文 key」，不是「拿到这个用户账户的人取不到 key」——
同一用户会话里的进程可以请求钥匙串。macOS 会弹一次授权，那是系统在说话。

### H8 三个静默失败（v3.0 R13-C）

1. **示例配置缺必填段**：`config.example.toml` 补上 `kernel/runtime/plugins/providers`；
   `config::tests::every_shipped_example_config_parses_as_a_full_config` 遍历仓库内所有 `*.example.toml`
   并按 `Config` 真正加载；`config::tests::a_config_missing_a_required_table_is_still_an_error` 断言缺段仍然报错，
   且 `load_auto` 把原因记进 `Config::last_load_error()`（设置页红条显示），不再只是 `warn` 后静默退回默认。
2. **审批浮条盖住卡片按钮**：`#dialogue.approval-open` 预留浮条高度并把卡片滚到浮条之上，
   卡片自己的「允许这次」重新可点。真机几何断言：`scripts/smoke.py` 场景 9 `approval-geometry`，
   1440×900 与 1180×720 两个窗口下，卡片按钮中心 `elementFromPoint` 必须命中按钮本身、卡片底边不得压到浮条顶边，
   并且**点卡片那颗按钮**要真的把审批结掉。
3. **关窗不退进程**：`close-app` 在最后一个窗口关闭时走 `on_last_window_closed()`，有回合在跑先弹「仍有任务在跑」，
   取消则把窗口 `show()` 回来（不留无窗进程），确认或没有任务则 `app.exit(0)`。
   QA 钩子 `CLOSE_QA_CLOSE_AFTER_MS` 调的是**同一个函数**，所以 `ps` 证据对应的就是 X 按钮那条路径。

## 2 没做什么（以及为什么）

### 内核级沙箱——v3.2 起默认构建已启用

（2026-12-15 v3.2 更新：此前「默认构建只有进程内白名单」的口径已经过时。）
现在默认构建在三个桌面平台都包裹子进程：macOS **Seatbelt**（`sandbox-exec` + 自校验 SBPL）、
Linux **bwrap → Landlock**（功能探测按序回退，Landlock 在 `pre_exec` 应用规则集）、
Windows **ACL 受限令牌**（`close-sandbox-runner`）。能力由运行时探测决定：
`capability()` 只有在探测成功时才报 `kernel`；`close sandbox show` / `/api/sandbox/status`
同时报告 `runner` 与 `enforcement`（`full` / `partial`，Windows ACL 与 Landlock ABI 1–2 为 partial）。
探测失败时受限调用 fail-closed（`SANDBOX_UNAVAILABLE`），不会悄悄无沙箱运行；
网络不在沙箱词表内，仍由出站策略（见下一节）约束。逐模块对照见 `docs/v3/SANDBOX-APPROVAL.md`。

### 子进程与插件的出站管控——没有

上面 H7 的策略是本进程的。要把 `run_shell` 的子进程、hook 脚本、MCP 子进程、插件的 socket
也管住，需要代理模式或各平台的内核手段（macOS 有 seatbelt 的网络规则，Linux 要 netns/nftables，
Windows 要 WFP/AppContainer），每一套都要独立验证「在那个平台上真的挡住了」。
本轮没有做，所以这里写清楚：**子进程与插件的出站不受 [net] 三档约束**。
不要把它读成「已具备出站管控」。

### 一次调用跑多步代码——没有

工具仍然是一次调用一次执行，没有 REPL / 内核会话。「改写 → 运行 → 再改写」还是多轮。
原因：这需要一个持久的执行上下文和它的生命周期（谁清理、谁超时、上一个会话的变量怎么办），
那是能力扩展，不是加固；把它塞进这一轮只会让两件事都做不干净。

### 同类面板多实例——没有

画布和侧边对话各只有一个实例（一份 `canvas.json`、一份 `sidechat.json`）。
多实例要改状态模型：每个实例一个 id、持久化分片、关闭语义、以及「重启后恢复哪一个」。
这和资源上限收口无关，本轮不做。

## 3 停止线

加固到此为止。

之后只在出现**具体缺陷**时单点修：一条缺陷、一条能复现它的测试、一次提交，
不做「整体加固」「全面体检」「顺手把这块也收一收」这类没有边界的工程。
如果将来要再开一轮加固，起点是先写清楚这一轮留下的具体失败，而不是再列一遍清单。
