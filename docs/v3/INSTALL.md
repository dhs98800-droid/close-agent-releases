# Close Agent 安装说明

> 适用于 4.3.x 交付；版本号以 `close --version` 为准。

## 装

1. 打开 `Close-Agent-<ver>-macOS-arm64.dmg`，把 **Close Agent** 拖进 `/Applications`。
2. 首次打开若被系统拦下（“无法验证开发者”），到 **系统设置 → 隐私与安全性**，点「仍要打开」。
3. 首次打开时会弹一次「想要使用存储在钥匙串中的机密信息」，点 **允许**（或“始终允许”）。

## 关于“未授权”（重要）

钥匙串条目记着“哪个程序可以读它”，凭据是**程序签名**。本版是临时签名，
因此：

- **首次安装**：系统问一次，允许即可；
- **每次重装**：签名变了，系统会**再问一次**，这是临时签名的固有行为，不是故障；
- 如果设置页显示「N 个模型的密钥无法从钥匙串读取 · 未授权」，点那一行的「重试钥匙串」并允许即可；
- 如果条目已经不存在，用「重新填写」重填；也可以临时切明文（会写入 `config.toml`，可随时改回钥匙串）。

**永久解决**的办法只有一个：用 Developer ID 正式签名并 notarize。那样重装不再需要重新授权。

## 数据与配置在哪

- 配置：`~/.close-code/config.toml`（密钥以 `api_key_ref` 形式引用钥匙串；若你选择明文，则在此文件中）
- 数据：`~/.local/share/close/`（会话库 `close.db`、撤销快照 `close_journal/`、附件、日志）
- 日志：`~/.local/share/close/logs/close-app.log`（按 8MB 轮转，保留一代）

## 卸载与回滚

卸载：
```
osascript -e 'quit app "Close Agent"'
rm -rf "/Applications/Close Agent.app"
```
数据与配置不会被删除；如需彻底清除，再删 `~/.close-code` 与 `~/.local/share/close`。

回滚到上一版：退出 App → 用上一版 DMG 重新拖进 `/Applications`。
**回滚后钥匙串会再问一次**（签名变化）。

## 已知限制

> 口径以本节为准。`CHANGELOG-3.0.0.md` 的「已知限制」里那句「只有 macOS 有真沙箱」与代码不符：
> 已发布的记录不改写，正确版本见下（三条代码依据都写在 bullet 里）。

- **默认构建就是内核级沙箱（三平台都在默认构建里）。** macOS 走 **Seatbelt**
  （`sandbox-exec` + 自校验 SBPL profile），Linux 按 **bwrap → Landlock** 顺序做功能探测
  （Landlock 在子进程 `pre_exec` 里应用规则集，ABI 1–2 诚实标注 `partial`，ABI ≥3 为 `full`），
  Windows 走 **ACL 受限令牌**（`WRITE_RESTRICTED` token + 能力 SID，由 `close-sandbox-runner`
  执行，诚实标注 `partial`）。平台差异只放在 `cfg(target_os)` 分支与运行时探测里，不再有默认关闭的
  `platform-native` 平台后端特性（该名字现在只用于可选 PTY）。`close sandbox show`、
  `GET /api/sandbox/status` 与设置页会显示 `capability: kernel` 以及 `runner` / `enforcement`；
  本机探测不到任何后端时报告 `policy-only` 并 **fail-closed**（`SANDBOX_UNAVAILABLE`），
  不会悄悄无沙箱运行。Windows / 旧版 Landlock 的 `partial` 边界与 SSH 远程沙箱见
  `docs/v3/SANDBOX-APPROVAL.md`。（2026-12-15 v3.2 更正：此前「所有平台没有内核级沙箱」口径已过时。）
- 审批等待有服务端上限（`approval_timeout_secs`，默认 600 秒）；到点返回明确的超时结果，不会一直挂住。
- 协议层（`close-app-server`）已接入 GUI：`/api/events` 与命令通过它协商，`close attach` 可连到运行中的 app。
- 断线续传/事件重放只保存在当前进程的 turn ring 里；重启 app 后再用它连接会得到 `unknown_turn`，需要重新发起对话。
- 会话搜索入口（GUI 搜索框 / `close session search`）按会话标题与消息正文做 FTS5 全文检索（trigram）；结果带分组片段、高亮与 `message_id` 跳转，`close session show <id> --at <message_id>` 可打开命中的上下文；短查询或 FTS 语法字符退回字面 LIKE，索引缺失/旧版会自动重建或明确提示降级。
- **Close** 模式仍是 Beta：`close item dispatch` 需要桌面 app 正在运行；CLI 进程本身不承担 agent。
- 完整路线图与 good first issue 清单见根 `README.md` 的「Known limitations and roadmap」与 `docs/CAPABILITY-MATRIX.md`；治理与商标规则见 `GOVERNANCE.md`、`TRADEMARK.md`。
