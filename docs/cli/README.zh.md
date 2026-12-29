# CLI 文档

`close` 二进制既是可脚本化的命令行客户端，也是交互式终端界面的启动器。本目录
记录命令面、TUI 与输出契约。

## 入口

- `close <command>` 运行一条命令后退出。除 `app` 外，命令不会打开 TUI。
- 在终端中直接运行 `close` 会打开 TUI；没有 TTY 时裸 `close` 在 stderr 打印
  拒绝提示并以 2 退出。
- `close --help` 列出全部命令；`close <command> --help` 显示单个命令的选项。

## 共同行为

- `--no-color`（或 `NO_COLOR=1` / `CLOSE_NO_COLOR=1`）关闭 ANSI 颜色。
- 数据路径遵循 `CLOSE_CODE_HOME` 与 `CLOSE_CODE_DATA_DIR`；测试与脚本应始终同时
  设置两者。
- CLI 输出固定为英文（v5.0.0）。`CLOSE_LANG` 与 locale 变量不会把终端切换到
  其他语言；桌面 GUI 保留自己的多语言切换（`close-gui/web/i18n-*.js`）。
- 文档中标注 `--json` 的命令输出稳定 JSON，便于脚本消费。

## 文档

- `docs/cli/reference.md` —— 命令分组、用途与可脚本化输出。
- `docs/cli/tui.md` —— TUI 按键、折叠活动块、旁注与斜杠命令。
