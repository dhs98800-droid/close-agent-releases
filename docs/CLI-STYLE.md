# Close CLI 样式规范 v1（草案）

> 状态：**已落地（分段实现，1.1.10 起；4.0.2 补齐三行式错误、退出码 4/5、doctor 与 shell 补全）**。
> §1 的盘点保留 1.1.9 基线的实测记录，作为规范来源；当前实现与保留项见 §13。

## 0. 一句话

CLI 只负责三件事：**报事实**（stdout）、**报过程**（stderr）、**报判断**（exit code）。
其余都是装饰。现状的问题是装饰有 8 种方言，而判断只有 2 个值。

## 1. 现状盘点（每条都可复算）

| 指标 | 实测值 | 命令 |
|---|---|---|
| 顶层子命令 | 14 | `awk '/^enum Command \{/,/^\}/' close-cli/src/main.rs \| grep -c` |
| `println!` 输出点 | 85 | `grep -c 'println!' close-cli/src/main.rs` |
| 硬编码列宽 `{:<N}` | 22 处、12 种宽度 | `grep -o '{:<[0-9]*}' close-cli/src/main.rs \| sort \| uniq -c` |
| TTY 下的 ANSI 颜色 | **0 个 ESC 序列** | `script -q /dev/null close usage \| grep -c $'\033'` |
| 输出方言 | **8 种**（下表） | 人工分类，逐条给行号 |
| 退出码取值 | **0 / 1** | 仅 `main.rs:1015` 一处 `process::exit`，其余靠 anyhow |

### 1.1 八种方言

| # | 形态 | 样例 | 位置 |
|---|---|---|---|
| 1 | ASCII 框图 | `+---…---+` / `\|  Kernel tasks : 3  \|` | `main.rs:805-820` |
| 2 | 38 个短横的分隔线 | `--------------------------------------` | `main.rs:848,871` |
| 3 | `k=v` 单行 | `map: files=9341 symbols=108544 …` | `main.rs:1094-1103` |
| 4 | `[trace] k=v` | `[trace] usage prompt=7127 …` | `main.rs:854-869` |
| 5 | 状态前缀 | `ok    name  (3 tools)` / `fail  name  (…)` | `main.rs:370-372` |
| 6 | 列表项 | `  - apply_patch: Apply a FREEFORM patch…` | `main.rs:900` |
| 7 | 大写表头 + 硬编码列宽 | `NAME  WIRE  MODEL  BASE URL  ACTIVE` | `main.rs:1201-1208` |
| 8 | 句子里夹数字 | `installed plugin 'x' -> /path (signature verified; blake3 …)` | `main.rs:453` |

`usage` 是第 9 种：`{:<12}` + `·` 分隔 + `By model:` 二级标题（`main.rs:1416-1437`）。
`self-test` 的框宽写死 38 列，数字变宽会错位（`{:<26}|` 在 `:808`）。

### 1.2 三个 P0 硬伤（不是审美问题）

**(a) 所有参数错误都被吞进 TUI。** `main.rs:299-305` 把 `try_parse` 的 `Err(_)` 一律
当成"双击启动"送去 `tui::run_tui()`，而它第一件事是 `enable_raw_mode()`
（`tui/mod.rs:39`）。实测：

```
close modles          → exit=1  Error: Device not configured (os error 6)
close models lst      → exit=1  Error: Device not configured (os error 6)
close --badflag       → exit=1  Error: Device not configured (os error 6)
```

拼错一个字母，用户看到的是一个和拼写毫无关系的 POSIX 错误。clap 本来已经写好了
`error: unexpected argument '--badflag'`，被这行 `Err(_)` 丢掉了。

**(b) 过程信息与答案同流。** `--trace` 的四行 `[trace] …` 走 `println!`
（`main.rs:854-869`），所以 `close ask "…" --trace > answer.txt` 的答案文件里混进
token 计数。只有工具轨迹走了 `eprintln!`（`main.rs:787`）。

**(c) 退出码没有语义。** 只有 0 与 1。脚本无法区分"没配置"（该去填 key）、
"策略拒绝"（该改 sandbox）、"上游 5xx"（该重试）。实测：
`close plugin info nope` → exit=1，`close tools` → exit=0，其余皆同。

### 1.3 另外两条事实（与本规范相关，但属于实现缺陷）

- 应用内 CLI 二进制 `close --version` 打印 **1.1.7**，而 `close-cli/Cargo.toml` 与
  `CFBundleShortVersionString` 都是 1.1.9 —— 打包时没有重建 `close-cli`。
- TUI 用的是 ANSI 原名色（`Color::Cyan/Magenta/Green/Yellow`，`tui/render.rs` 共 20 处），
  而 GUI 用的是 `--ink #1d1d1f`、`--err #8B3A3A` 这套低饱和纸感色。同一个产品的两种视觉语言。

## 2. 四条原则

1. **一条命令 = 一个事实 + 一个判断 + 一句下一步。** 三样缺一，用户就得去猜。
2. **三个通道各管一件事。** stdout 只放数据，stderr 只放过程，退出码只放判断。
   任何"人读的进度"进 stdout 都是 bug。
3. **人看默认，机器按需，同一份事实。** `--format` 不是第二套渲染逻辑，
   而是同一份 `data` 的另一种排版。
4. **颜色是语义，不是装饰。** 去掉颜色后信息一条不少；颜色只是加速。

## 3. 命名与参数

- 顶层只有两种：**名词组**（`models` `plugins` `mcp` `usage` `sessions`）与
  **单动作**（`ask` `fix` `map` `eval` `export`）。动词不和名词组混在同层。
- 集合名一律复数：`plugin` → `plugins`，旧名保留为隐藏 alias（`#[command(hide = true)]`）。
- 参数：kebab-case；布尔一律 `--x` / `--no-x` 成对；值的默认值必须在 `--help` 里可见。
- `--json` 保留为 `--format json` 的别名，不删（已有脚本在用）。
- 帮助文本：一行英文摘要 ≤ 72 字符，细节进 `--help` 正文。现状 `ask --wire` 的注释有
  5 行解释进了 `--help`，那不是帮助，那是 changelog。

## 4. 排印：只允许 7 个原语

任何输出都必须能拆成这 7 个原语的组合；拆不出来的形态就是新方言，不允许。

| 原语 | 形态 | 规则 |
|---|---|---|
| `head` | `models list`　右侧 `5 profiles` | 小写命令路径；后面**一个**空行；不加 `===`、不加框 |
| `row` | 列间 2 空格；文本左对齐、数字右对齐 | 列宽按内容算，不写死；末列不补空格 |
| `kv` | `wire      openai` | 键宽 = min(最长键, 14) + 2；折断时悬挂缩进 2 |
| `status` | 行首 2 列：`✓` `✗` `!` `·` 后接 1 空格 | 必须同时有文字，不允许只靠符号 |
| `note` | `  hint: close models list` | 固定 2 空格缩进，`dim` 色 |
| `bullet` | `⏺ apply_patch` | 块的第一行；`accent` 色符号 + 粗体名字 |
| `elbow` | `  ⎿ Apply a FREEFORM patch…` | 块的第二行；2 空格缩进 + `dim` 色 |

后两个是本规范落地时补的（`close-cli/src/style.rs`）：`close tools` 有 40 条、每条
几百字的描述，用 `row` 排出来就是一堵墙，用 `bullet`+`elbow` 才是可读的块。
这是**规范新增**，不是实现违规——所以写在这里，而不是留在代码注释里。

**禁止**：`+---+` 框、≥3 个同字符的整行分隔线、硬编码 `{:<26}`、一行里出现两种分隔符、
在 `row` 里换行。

**宽度**：`W = min($COLUMNS, 100)`，非 TTY 时 `W = 80`。溢出时按优先级截断
（最后一列先截），截断符号 `…`；路径类值保留尾部（`/…/plugins/x.wasm`）。

样张（`close models list`）：

```
models list                                    5 profiles

  model-fast         openai     model-fast         api.example.com
  model-pro          openai     model-pro          api.example.com
  flint-40b-a2.5b    openai     flint-40b-a2.5b    127.0.0.1:8084
✓ model-local        openai     model-local        127.0.0.1:11434
```

## 5. 调色板（从 GUI 派生，不新造）

| token | 用途 | 亮色（= GUI 现值） | 暗色 | 8 色回退 |
|---|---|---|---|---|
| `ink` | 正文 | `#1d1d1f`（`--ink`） | `#e8e8ed` | 默认 |
| `dim` | 计数/次要 | `#6e6e73`（`--muted`） | `#8e8e93` | `2` (faint) |
| `ok` | 成功 | `#3A6B4A`（`--ok`） | `#7FBF8F` | `32` |
| `warn` | 警告 | `#8B6B4A`（`--warn`） | `#C9A46A` | `33` |
| `err` | 失败 | `#8B3A3A`（`--err`） | `#D98A8A` | `31` |
| `accent` | 当前项 | `#4F46E5`（`--accent`） | `#A5A0FF` | `35` |

判定顺序：`NO_COLOR` 或 `--no-color` 或非 TTY → 无色；否则 `CLOSE_THEME=light|dark`
优先，其次看 `COLORFGBG` 末段（`<8` 判暗底），默认亮；`COLORTERM` 含 `truecolor`
用上表 hex，否则退 8 色。暗色列的三个值是新给的，**未经实机比对**。

## 6. 退出码

| 码 | 含义 | 谁产生 |
|---|---|---|
| 0 | 成功 | 正常返回 |
| 1 | 运行失败（工具报错、文件不存在、上游 4xx/5xx 之外的确定失败） | anyhow |
| 2 | 用法错误（未知参数、缺必填、拼错子命令） | clap |
| 3 | 未配置（无可用 provider / 缺 key） | `ensure_configured` |
| 4 | 能力策略拒绝（sandbox / allowlist） | `main::report_cli_error`：`SANDBOX_UNAVAILABLE` / sandbox 拒绝类错误 |
| 5 | 上游失败（连接、超时、5xx / provider error） | `main::report_cli_error`：provider / HTTP 5xx / 429 / 连接失败 |
| 130 | 被 Ctrl+C 中断 | SIGINT |

脚本只需要记 0/2/3/4/5；130 交给 shell。

## 7. 错误文案：固定三行

```
close: ✗ models: profile 'gpt' not found
       config: ~/.close-code/config.toml (5 profiles)
  hint: close models list
```

- 第 1 行：`close: ✗ <域>: <事实>`，一句话说**发生了什么**，不写栈、不写 OS errno。
- 第 2 行：**在哪**发生的（配置文件、目录、端点），可用 `~` 缩写。
- 第 3 行：`hint:` **下一步命令**，必须是可复制执行的一条。

对照现状（`plugin info nope`）：`Error: plugin 'nope' not found in ~/.close-code/plugins`
—— 无下一步，且把主目录绝对路径印进日志。`ensure_configured`（`main.rs:699-704`）
是全项目唯一有下一步的，但用了 `⚠` + 三条编号，与三行式不兼容，需要合并。

## 8. 进度与流式

| 场景 | 形态 |
|---|---|
| TTY | stderr 单行原地覆写：`⠋ asking… 3 steps · 12.4k tok`，结束清行 |
| 非 TTY | 每事件一行：`[tool] grep ok 12ms args=…` |
| `--quiet` | 只留最终事实 |
| `--verbose` | 现状 `--trace` 的全部字段 |

事件行格式固定：`[<kind>] <name> <status> <ms>ms <key=value>…`，`kind ∈ tool|mcp|http`。

## 9. 机器模式

全局 `--format text|json|jsonl|md`（`--json` = `--format json`）。

`json` 信封（每个命令同一个外壳，`data` 才是命令自己的形状）：

```json
{"v":1,"ok":true,"cmd":"models.list","data":{"profiles":[...]},"usage":null,"ms":12}
{"v":1,"ok":false,"cmd":"models.list","error":{"code":"config","message":"…","hint":"close models add …"}}
```

`jsonl` 只用于长任务（`ask`/`fix`/`eval`），事件名固定六个：
`run.started` `step.started` `tool.called` `tool.result` `run.finished` `error`。

**硬约束**：`data` 只有一份来源。`--format` 只换排版，不许出现"JSON 里有的字段文本输出没有"。

## 10. 逐命令迁移

| 命令 | 现状方言 | 目标 |
|---|---|---|
| `self-test` | 框图（#1） | `kv` 五行 + `✓ event bus ok` |
| `ask` | 分隔线 + `Answer:`（#2） | `head` + 正文 + `· 3 steps · 12.4k tok`；trace 全部转 stderr |
| `tools` | 列表项（#6） | `row`：`name` + 一句摘要（截断到一列） |
| `models list` | 大写表头（#7） | `row` + `✓` 标当前 |
| `models discover/add/use/remove` | 句子（#8） | `✓ <动作>: <对象>` 一行 |
| `usage` | 二级标题 + `·`（第 9 种） | `kv` 四行 + `row` 的按模型表 |
| `map` | `k=v`（#3） | `kv` + 可选 `--print` 正文 |
| `sandbox show` | `key: value` 混合 | `kv`；allowlist 折行悬挂缩进 |
| `mcp list` | `ok/fail`（#5） | `✓`/`✗` + 工具数 |
| `plugins list` | `id v1.0 1234 bytes` | `row`：id / 版本 / 大小 / 签名状态 |
| `eval` / `fix` | 摘要句 | `head` + `row` + 末行判定 |
| `export` | 直接吐正文 | 不变（正文就是事实），加 `--format md` 已有 |
| `evolve` | 多段叙述 | `step.started` 风格：每步一行 |

## 11. 验收（可脚本化，6 条）

```sh
# 1 用法错误必须走 clap 并 exit=2，且不得进入 TUI
close --badflag; echo $?                      # 期望 2，stderr 含 "error:"
# 2 过程信息不得进 stdout
close ask "x" --provider mock --trace >/tmp/a.txt 2>/tmp/b.txt
grep -c '\[trace\]' /tmp/a.txt                # 期望 0
# 3 非 TTY 零颜色
close usage | grep -c $'\033'                 # 期望 0
# 4 JSON 可解析且外壳齐备
close models list --format json | jq -e '.v==1 and .ok and .cmd' >/dev/null
# 5 表格不溢出：40/80/120 列下最长行 ≤ W
for w in 40 80 120; do COLUMNS=$w close models list | awk '{print length}' | sort -rn | head -1; done
# 6 帮助不超过 60 行
close --help | wc -l
```

## 12. 本规范不做的事

- 不改任何现有 flag 名，只增不删（脚本兼容）。
- 不引入 clap 之外的解析器；不引第三方颜色 crate（`anstyle` 之外自写 30 行即可）。
- 不改 TUI 布局与键位；TUI 换色另立一条。
- 不新增命令。`sessions` / `resume` / 预算硬上限属于功能议题，
  见 `CLI-调研-2026-12-02`，不塞进样式规范。
- 不做 i18n 框架。`detect_language()`（`main.rs:515`，当前 `#[allow(dead_code)]`）
  已经是现成钩子：文案按 `LANG` 出中/英，但**结构、符号、退出码不翻译**。

## 13. 实现状态（1.1.10 落地，4.0.2 复核）

代码在 `close-cli/src/style.rs`（唯一发 ANSI 的地方）；`close-cli/tests/style_contract.rs`
把下面的不变式钉成 10 条测试，`style.rs` 内另有 6 条单元测试（宽度/截断/对齐/零 ANSI）。

**已接线的命令**：`--help`（词标 + examples）、裸 `close` 的拒绝（词标 + 三行）、
`models list`、`providers`、`tools`（`--all` 打全文）、`usage`、`plugin list`、
`self-test`、`ensure_configured`（改三行式并 `exit 3`）、`ask --trace` 的 `[tool]` 行
（机器格式不变，只在 TTY 给状态上色）。

**颜色判定**（`Style::resolve`）：`NO_COLOR` / `CLICOLOR=0` / `TERM=dumb` / 非 TTY /
`--no-color` / `CLOSE_NO_COLOR=1` 任一成立即无色；`COLORTERM` 含 `truecolor` 用 24 位，
否则 8 色；`CLOSE_THEME` 或 `COLORFGBG` 决定亮/暗。`--no-color` 与上述环境变量在**解析
之前**从 argv/env 读（`style::disabled_by_env`），因为帮助是解析器自己打的；并且必须同时
把 clap 的 `ColorChoice` 设成 `Never`——只关掉我们的装饰，clap 仍会给 `Usage:` 和占位符上色，
`--no-color --help` 会剩 22 条序列。

**实测**（真实 TTY，`script -q /dev/null`；数字是 **ESC 字符数**，不是含 ESC 的行数）：

| 场景 | ESC 字符 | 其中 24 位色 |
|---|---|---|
| TTY `models list` | 30 | 14 |
| TTY `--no-color` | 0 | 0 |
| TTY `NO_COLOR=1` | 0 | 0 |
| TTY `TERM=dumb` | 0 | 0 |
| TTY `--help` | 71 | — |
| TTY `--no-color --help` | 0 | 0 |
| TTY `CLOSE_NO_COLOR=1 --help` | 0 | 0 |
| TTY 无 `COLORTERM` | 30 | 0（退 8 色） |

修复前 `--no-color --help` 是 **53 个 ESC 字符 / 22 行**（clap 自己的 `Usage:` 与占位符），
这正是「只关自己的装饰不够」的证据。

**宽度**：`table` 先按内容算列宽，超宽时从末列往前收（收到 1 列也收），
最后整行再做一次硬截断；`note`（hint）**折行而不截断**——`close models add --name …
--base-url …` 在 40 列里放不下，截成 `…` 就成了一条跑不了的命令；`status` 与 `kv` 的值截断。
`--help` 靠 clap 的 `wrap_help` 特性 + `term_width(W)` 折行，否则 clap 在管道上按 100 列排。
实测（`models list` / `providers` / `tools` / `self-test` / `plugin list` / `--help`）：
`COLUMNS=40` 最长 40、`60` 最长 60、`80` 最长 80、`120` 最长 100，无一行溢出。

**4.0.2 复核状态**（已补齐 / 保留及原因）：

- **已补齐 — §7 三行式错误**：`main::report_cli_error` 对所有顶层错误统一输出
  `close: ✗ <事实>`、缩进详情行与 `  hint:` 下一步，保留原错误消息（脚本测试仍能按子串匹配）。
- **已补齐 — §6 退出码**：1 = 运行失败，2 = 用法错误（clap），3 = 未配置（`ensure_configured`），
  4 = 能力策略拒绝（`SANDBOX_UNAVAILABLE` / sandbox 拒绝），5 = 上游失败（provider / HTTP 5xx / 429 / 连接失败）；
  `close app` 找不到 `.app` 改为三行式 + exit 1，不再借用 5。
- **已补齐 — 调色板对比度**：`close-cli/src/style.rs` 的
  `every_token_clears_wcag_on_the_backgrounds_people_actually_use` 覆盖 7 种背景（含 3 种深色）
  并断言 4.5:1；真实设备观感比对仍属人工视觉项，已不阻塞契约。
- **保留 — §8 单行覆写进度行 / spinner**：非 TTY 与 `--trace` 已有逐事件行，`ask` 的 TTY 单行覆写需要
  PTY 行为验收，且当前逐事件行已有测试锁定；作为视觉优化留给后续版本，不引入行为风险。
- **保留 — §9 全局 `--format text|json|jsonl|md`**：现有逐命令 `--json` 是已发布脚本契约，
  改成统一信封（`v/ok/cmd/data`）会改变输出形状，属于破坏性变更，需在主版本统一设计。
- **保留 — §10 剩余命令的逐原语重写**：`fix` / `sandbox` / `map` / `evolve` / `mcp` /
  `export` / `plugin add|remove|info` 的现有输出都有测试与脚本兼容约束，4.0.2 不改变其输出结构。
- **保留 — §5 暗色值人工比对**：数值对比度已自动化；肉眼比对需要人工终端样张，不影响功能正确性。
