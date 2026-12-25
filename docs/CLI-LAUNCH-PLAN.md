# 终端 ↔ 图标：Close 的双入口方案（CLI-first）

> 目标一句话：**终端里敲 `close` 只可能是 CLI，双击图标只可能是 GUI；两者之间不存在"猜"。**
> 本文是设计与实施方案；P0 已在 1.1.10 落地，4.0.2 补齐 P1 的 `close doctor` 与 P2 的 shell 补全（状态表见 §12）。§1 的"现状"保留 1.1.9 基线的实测记录，作为设计背景。

---

## 1. 现状（实测，非推断）

| # | 事实 | 证据 |
|---|---|---|
| 1 | GUI 与 CLI 已经是**两个独立二进制** | `Contents/MacOS/close-app`（27M，Tauri）与 `Contents/Resources/close-cli/close`（18.6M）；`CFBundleExecutable = close-app` |
| 2 | GUI 二进制**不解析任何参数** | `close-app/src/main.rs:43-48` 只有 `close_app_lib::run()`（:48），全文无 argv 处理——传什么参数都是开窗 |
| 3 | `close` **不在 PATH 上** | 仓库 `build.sh` / `scripts/*` 中零处 `ln -s` / `/usr/local/bin`；用户只能写全路径 |
| 4 | **任何解析失败都落进 TUI** | `close-cli/src/main.rs:307`：`Err(_) => return tui::run_tui()` |
| 5 | 于是非 TTY 下得到一条无关的错误 | `close modles </dev/null` → `Error: Device not configured (os error 6)`，exit **1**；clap 写好的 "unrecognized subcommand" 被丢弃 |
| 6 | 裸 `close` 在真 TTY 里进全屏 TUI | pty 实测输出 `ESC[?1049h`（alternate screen），被 kill 前无退出 |
| 7 | 打包出去的 CLI 版本号落后 | `Resources/close-cli/close --version` → **close 1.1.7**，而 app 是 1.1.9（`build.sh:410` 建了 CLI，但 1.1.9 只重打了 bundle） |
| 8 | 没有单实例约束 | `grep single_instance close-app/` 零命中；两次启动会有两个窗口 |
| 9 | 无 CLI 集成测试 | `close-cli/` 下无 `tests/`；全仓库无 `assert_cmd` |

**结论**：架构上其实已经分开了（事实 1），缺的是**入口约定**（事实 3）和**一次错误的兜底**（事实 4）。
现在的问题不是"要不要拆"，而是"把已拆的两个用一条明确规则接上"。

---

## 2. 不变量（每一条都能被测试证明）

- **I1** 在终端执行任何 `close …`，**绝不**创建 GUI 进程。
- **I2** 双击图标 / LaunchServices 启动 `.app`，**绝不**创建 CLI 进程、绝不打印到 stdout。
- **I3** 拼错命令或未知 flag：stderr 给出 clap 的原文提示 + `exit 2`，**不进入任何全屏界面**。
- **I4** 裸 `close`：TTY → 交互界面（沿用现有 TUI）；非 TTY → 三行式说明 + `exit 2`。
- **I5** 安装后 `close` 在 PATH 上，不需要绝对路径、不需要 `cd`。
- **I6** GUI 已在运行时再次启动，聚焦已有窗口，不开第二个（当前不成立，见事实 8）。
- **I7** `close --version` 与 app 版本一致（当前不成立，见事实 7）。

I1/I2 靠**入口区分**保证，不靠运行时嗅探——理由见 §3。

---

## 3. 选型

| 方案 | 做法 | 可靠性 | 跨平台 | 升级安全 | 成本 |
|---|---|---|---|---|---|
| **A. 单二进制 + 嗅探** | `close` 符号链接指向 `close-app`，靠 `argv[0]` / `isatty` / 参数判断 | 低。Windows 下 `.exe` 同名、`cmd` 包装、IDE 内置终端都会误导 | 差 | 差 | 中 |
| **B. 双二进制 + PATH 启动器**（推荐） | GUI 保持 `close-app`；新增 `close` 启动器 → bundle 内 CLI | 高，无歧义 | 好 | 好（路径不变，替换即生效） | 低 |
| **C. 命令行全转发给 GUI** | `close ask …` 通过 IPC 交给 GUI 执行 | 低：CLI 变成 GUI 的客户端，headless 场景全废 | 差 | — | 高 |

**选 B。** 理由不是"简单"，是它**没有猜测**：

- A 的核心缺陷正是我们现在这个 bug 的同类——把"解析失败"当成"启动意图"。换一个嗅探维度（`isatty`）只是换了个猜测对象；SSH、CI、`| tee`、IDE 终端里 `isatty` 会说谎。
- B 里 GUI 与 CLI 是**两个文件**，调用哪个由路径决定，操作系统替我们做了判定。双击走 LaunchServices（`close-app`），终端走 PATH（`close`），两条路物理隔离。
- 这条命令是 PATH 上的独立程序，桌面应用是另一个东西；终端命令不会去点开 app。

---

## 4. 结构

```
/Applications/Close Agent.app/
├── Contents/MacOS/close-app                      ← GUI 唯一入口（图标 / open -a）
└── Contents/Resources/close-cli/
    ├── close                                     ← CLI 真身（18.6M）
    └── install.json                              ← 新增：{"app":"/Applications/Close Agent.app","version":"1.1.9"}

~/.local/bin/close                                ← 新增：10 行启动器（PATH 上）
        │ exec
        └──▶ Contents/Resources/close-cli/close "$@"
```

启动器（原型已跑通，见 §9）：

```sh
#!/bin/sh
set -eu
APP="${CLOSE_APP_PATH:-}"
if [ -z "$APP" ]; then
  for c in "/Applications/Close Agent.app" "$HOME/Applications/Close Agent.app"; do
    if [ -x "$c/Contents/Resources/close-cli/close" ]; then APP="$c"; break; fi
  done
fi
if [ -z "$APP" ]; then
  printf 'close: Close Agent.app not found.\n  install to /Applications, or set CLOSE_APP_PATH=<path to .app>\n' >&2
  exit 127
fi
exec "$APP/Contents/Resources/close-cli/close" "$@"
```

**为什么是脚本而不是裸 symlink**：app 被移动/重命名后 symlink 立刻断；脚本可以按 `install.json` → `/Applications` → `$HOME/Applications` 顺序解析，并在 `close doctor` 里一键修复。**为什么不在 `/usr/local/bin`**：那里需要 sudo，而我们要求"装完即用、不弹管理员框"。

各平台落地：

| 平台 | CLI 暴露方式 | GUI 入口 | PATH 注入 |
|---|---|---|---|
| macOS | `~/.local/bin/close` 脚本 | `close-app`（LaunchServices） | 首次启动写 `~/.zprofile` 的 marker block（`# >>> close >>>`） |
| Linux | deb 内 `/usr/lib/close-agent/close-cli/close` + `/usr/bin/close` 符号链接 | `.desktop` → `/usr/bin/close-agent` | 无需（`/usr/bin` 已在 PATH） |
| Windows | `%LOCALAPPDATA%\Close\bin\close.exe`（安装时复制） | `Close Agent.exe` | `HKCU\Environment\Path` 追加（用户级，免管理员） |

---

## 5. 判定表（实现就照这张表写，不允许第三种行为）

| 入口 | 参数 | stdin | 行为 | 退出码 |
|---|---|---|---|---|
| `close-app`（图标 / `open -a`） | 任意 | — | GUI | — |
| `close` | 无 | TTY | 交互界面（TUI） | 0 |
| `close` | 无 | 非 TTY | 三行式：缺子命令 / 用 `close --help` / 交互请直接运行 | 2 |
| `close` | 合法子命令 | 任意 | 执行 | 0（失败见 CLI-STYLE §退出码） |
| `close` | `--help` / `--version` | 任意 | 标准输出 | 0 |
| `close` | 未知子命令 / 未知 flag / 非法值 | 任意 | clap 原文到 stderr | 2 |
| `close app`（别名 `gui`） | — | 任意 | **唯一**允许从终端起 GUI 的路径；已在运行则聚焦 | 0 |

`close app` 是显式意图，不违反 I1——I1 管的是"敲命令顺带开窗"。

---

## 6. 代码改动

### 6.1 `close-cli/src/main.rs:13-16` — 子命令改为可选

```rust
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,   // 裸调用不再是"解析错误"
}
```

### 6.2 `close-cli/src/main.rs:299-308` — 分类兜底（核心修复）

```rust
let cli = match Cli::try_parse() {
    Ok(cli) => cli,
    Err(e) => {
        use clap::error::ErrorKind::*;
        match e.kind() {
            DisplayHelp | DisplayVersion => { e.print().ok(); return Ok(()); }
            _ => { e.print().ok(); std::process::exit(2); }   // I3
        }
    }
};
let Some(cmd) = cli.command else {
    use std::io::IsTerminal;   // Rust ≥1.70；若要兼容更老工具链，用已依赖的 crossterm::tty::IsTty，同样零新依赖
    if std::io::stdin().is_terminal() { return tui::run_tui(); }
    eprintln!("close: no subcommand\n  close --help\n  交互界面请直接在终端运行 close");
    std::process::exit(2);                                    // I4
};
match cmd { /* 原样 */ }
```

### 6.3 新增 `Command::App`（`close app` / `close gui`）

```rust
/// Open or focus the desktop app
#[command(name = "app", alias = "gui")]
App,
```

实现：读 `install.json` 的 `app` 字段 → macOS `open -a <app>`；Windows/Linux 直接 spawn `close-app`。读不到就按 §4 的顺序解析（4.0.2 起也读 `~/.config/close/launcher.json`），仍失败则三行式提示 + `exit 1`（4.0.2 统一到 `CLI-STYLE §6`，`5` 归还给上游失败）。

### 6.4 `close-app` — 单实例（I6）

引入 `tauri-plugin-single-instance`，回调里聚焦已有窗口。这是唯一需要新增依赖的改动，`Cargo.lock` 会变。

### 6.5 版本一致性（I7）

`build.sh:410` 之后，把 `close-cli` 的版本写进 `install.json`，并让 `--version` 读同一来源（或直接复用 `CORE_VERSION`）。**顺带修掉事实 7**：1.1.9 的 bundle 里 CLI 仍是 1.1.7。

---

## 7. 安装 / 升级 / 卸载

**安装**：首次启动 GUI 时检查 `~/.local/bin/close` 是否存在 → 不存在则静默创建（脚本 + `chmod 755`），并在 `~/.zprofile` 追加 marker block；随后在界面上给一次可关闭的提示："终端里现在可以输入 `close`"。不弹管理员框。

**升级**：`.app` 路径不变 → 启动器无需改动，自动指向新 CLI；`install.json` 的 `version` 随包更新，供 `close doctor` 对比。

**卸载**：删 `~/.local/bin/close` 与 `~/.zprofile` 的 marker block（GUI 卸载流程里调用同一函数，避免残留）。

**`close doctor`**（新增，P1）：一次报告三件事——启动器是否在 PATH、解析到的 app 路径与版本、CLI 版本是否与 app 一致；每条给"下一步命令"。

---

## 8. 测试矩阵

自动化（`close-cli/tests/launch_contract.rs`，零新依赖，用 cargo 内建的 `env!("CARGO_BIN_EXE_close")`）：

| 用例 | 断言 |
|---|---|
| `close modles` | exit 2；stderr 含 `unrecognized subcommand`；**不含** `os error 6` |
| `close --badflag` | exit 2；stderr 含 `unexpected argument` |
| `close` + stdin `/dev/null` | exit 2；stderr 含 `no subcommand` |
| `close --help` | exit 0；stdout 含 `Usage` |
| `close --version` | exit 0；版本 == `CORE_VERSION` |

TTY 分支用 Python `pty` 写一条脚本测试（`scripts/tests/test-launch-pty.py`）：裸 `close` 必须出现 `ESC[?1049h`；`close --help` 在 pty 里**不得**出现该序列（防止将来又把 help 塞进 TUI）。

手动（一次性）：

1. 双击图标 → 只有窗口，终端无任何输出。
2. 终端 `close ask "hi"` → 只有文本，无窗口出现（`pgrep -f close-app` 前后不变）。
3. 终端 `close app` → 聚焦已有窗口。
4. `close modles` → 一段可读的 clap 提示，退出码 `echo $?` = 2。
5. 新开终端（未 source）→ `which close` 命中，`close --version` == app 版本。

---

## 9. 已做的原型验证

启动器放 `/tmp/close-launch/close`，指向装好的 1.1.9：

```
$ which close                 → /tmp/close-launch/close
$ close --version             → close 1.1.7        （事实 7 复现）
$ close modles </dev/null     → exit 1, "Device not configured (os error 6)"   （事实 4/5 复现）
$ script -q /dev/null close   → ESC[?1049h（进 TUI）                            （事实 6 复现）
```

即：**入口方案本身可用**，三个缺陷都是 CLI 内部逻辑，与启动器无关——修 §6.2 即可。

---

## 10. 分阶段

| 阶段 | 内容 | 验收 |
|---|---|---|
| **P0**（本版必须做完） | §6.1/6.2/6.3/6.5 + macOS 启动器 + `launch_contract` 5 条 + pty 脚本 | I1–I5、I7 全绿；`close modles` 不再出现 `os error 6` |
| **P1** | Windows/Linux 的 PATH 落地、`close doctor`、单实例（I6） | 三平台手动清单通过 |
| **P2** | `close upgrade`（自更新）、shell 补全（zsh/bash/fish） | 补全里 `close <TAB>` 列出全部子命令 |

P0 不做完就不发版：现在"终端命令落进 TUI"这一条，任何用户敲错一个字都会撞上。

---

## 11. 风险与未决

- **升级可能不重建 CLI**（事实 7 就是实例）。P0 里必须让打包流程对 CLI 版本做断言，否则下次还会发一个版本号对不上的 CLI。
- **Windows PATH 改了要新开终端**——文档里写明，`doctor` 里给提示。
- **保留（本机无法验证）**：`open -a` 在 app 已运行时的聚焦行为、Windows 下复制 `close.exe` 后与 GUI 的资源路径关系、Linux 里 `/usr/bin/close` 与某些发行版已有 `close` 命令冲突的可能性（需在 deb 里检查 `dpkg -S /usr/bin/close`）。这些需要对应平台真机/安装包，不阻塞源码树零待办。
- **已定（见 §12）**：启动器安装采用"静默 + 可撤销"，`CLOSE_NO_PATH_INSTALL=1` 可整体关闭。

## 12. 实现状态（P0 已落地，1.1.10）

§11 里"静默还是问一次"按**静默 + 可撤销**实现：`CLOSE_NO_PATH_INSTALL=1` 可整体关闭，
`launcher::uninstall_from` 逐字节还原 profile。

"逐字节"的机制：安装时把插图前补了几个换行记进块内一行
（`# close-install: separator-newlines=N`），卸载时按这个数删回去。第一版是猜的
（`while ends_with("\n\n") { pop() }`），对"文件末尾没有换行"和"末尾有空行"两种 profile
都会少还一个换行——二审用 6 种形状测出来了，现在 6 种全部往返一致（`v119_launcher_contract.rs`）。
没有这行记录的旧块（只存在于本轮开发期，从未发布）按补 1 个换行处理。

同时改了两处写盘：`write_text` 改为**临时文件 + rename**（中途崩溃不会留下被截断的
`.zprofile`），并且**写穿符号链接**（dotfile 常是指向 dotfiles 仓库的 symlink，直接 rename
会把链接换成普通文件）。

| 条目 | 位置 | 状态 |
|---|---|---|
| 子命令可选 | `close-cli/src/main.rs:19` | 完成 |
| 分类兜底（核心修复） | `close-cli/src/main.rs:306-336` | 完成：`DisplayHelp/Version` → 0，其余 → 2；裸调用按 stdin 分流 |
| `close app` / `alias gui` | `close-cli/src/main.rs:26`、`:421`、`:465` | 完成：`CLOSE_APP_PATH` → install.json → 本体所在 bundle → `/Applications` → `~/Applications`；macOS 走 `open -a` |
| 版本一致性 | `build.sh:419-443` | 完成：写 `install.json`；manifest 与 `CORE_VERSION` 比对；宿主可运行时再用 `--version` 比对二进制 |
| macOS 启动器 | `scripts/close-launcher.sh`（由 `close-core/src/launcher.rs:18` 以 `include_str!` 嵌入） | 完成 |
| 首次安装 + PATH | `close-core/src/launcher.rs:75`、`:151`；调用点 `close-app/src/lib.rs:23` | 完成：幂等；只写 `~/.local/bin/close` 与 `~/.zprofile` 的 marker block |
| 卸载 | `close-core/src/launcher.rs:101` | `uninstall_from` 完成并测试；保留：无 GUI 卸载按钮（macOS 把 .app 拖进废纸篓不会执行程序内代码，卸载器需独立安装包逻辑，不在源码树内）。 |
| 契约测试 | `close-cli/tests/launch_contract.rs`（5 条） | 完成 |
| 启动器契约测试 | `close-core/tests/v119_launcher_contract.rs`（8 条）+ `launcher.rs` 单元 3 条 | 完成：含 6 种 profile 形状的往返还原、symlink 写穿 |
| TTY 分支 | `scripts/tests/test-launch-pty.py` | 完成（进 TUI / help 不进 TUI） |
| 单实例插件（I6） | — | **保留**（macOS 经 `open -a` 的 LaunchServices 语义已单实例，实测 1→1；跨平台插件需新增 `tauri-plugin-single-instance` 依赖并做三平台打包实测，不在本机源码树可验证范围）。 |
| Windows / Linux PATH | `close-core/src/launcher.rs` + 各平台安装器 | **保留**（Linux deb `/usr/bin/close` 与 Windows `%LOCALAPPDATA%\Close\bin` 属安装器/打包步骤；本机仅 macOS，无法实测，源码树不加未验证的平台分支）。 |
| `close doctor` | `close-cli/src/doctor.rs`、`main.rs` | **完成（4.0.2）**：`close doctor [--json]` 报告 CLI/app 版本、bundle 解析、`~/.local/bin/close`、PATH、`.zprofile` 与 launcher.json，每条给下一步命令；`close-cli/tests/v402_todo_zero_cli.rs` 覆盖。 |
| shell 补全 | `close-cli/src/completions.rs`、`main.rs` | **完成（4.0.2）**：`close completions bash|zsh|fish` 从 clap 命令树生成脚本，测试见 `v402_todo_zero_cli.rs`。 |
