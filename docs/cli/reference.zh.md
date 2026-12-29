# CLI 参考

命令表由 `close-cli/src/main.rs` 中的 clap 定义。本页按用途分组，并注明哪些
命令适合脚本。

## Agent 与检查

| 命令 | 用途 |
|---|---|
| `close ask <task>` | 运行一个 agent 回合（默认 mock provider）；可指定 provider/profile、步数、wire、模型、推理与会话，以及自动化旗标 `--json`、`--output-schema`、`-C/--cd`、`--sandbox`、`--permission-mode`、`--approval-policy`、`--add-dir` |
| `close tools` | 列出共享工具面（`--all` 打印完整描述；`--guard` 查看守卫规则）；`tools stored` 列出持久化的自进化工具，`tools delete <name>` 删除一个 |
| `close providers` | 发现已配置与本地模型服务 |
| `close models` | 管理模型配置：list、discover、add、edit、use、remove；新增 `close vendor list\|set\|delete`（自定义厂商预设）与 `close image show\|set\|test`（图像生成端点） |
| `close usage` | 查看本地 token 用量账本 |
| `close map [dir]` | 打印“文件 → 符号 → 依赖”地图及其开销 |
| `close eval` | 运行离线评测套件并打印 JSON 报告 |
| `close fix` | 针对失败测试套件的有界修复循环 |
| `close self-test` | 运行时健康检查 |

## 安全与变更

| 命令 | 用途 |
|---|---|
| `close sandbox show` | 当前档位、能力、后端、执行级别、信任/预设 |
| `close sandbox check` | 让一条命令经过沙箱并报告 ALLOWED/DENIED |
| `close sandbox ssh` | 在远端主机上经 SSH 受限执行命令 |
| `close permission show\|catalog\|use\|rules` | 权限预设（read-only / workspace-write / danger-full-access）与持久化的命令前缀 allow/deny 规则表（`rules list`、`rules set --allow … --deny …`） |
| `close trust list\|show\|set\|clear` | 按项目的信任矩阵 |
| `close undo` | 回滚近期回合对文件的改动 |
| `close changes` | 列出近期回合改动的内容 |
| `close plan` | 显示会话的计划 / 待办清单 |
| `close jobs` | 列出后台任务 |
| `close allowlist` | 查看或修改永久允许的安全规则 |
| `close net status\|egress` | 出站网络模式、允许列表、限制与最近出站决策 |
| `close settings show\|set <key> <value>` | 读取或写入设置面板可写的全部字段（模型、能力开关、安全、裁判、网络、搜索、更新、工作区），校验语义与 GUI 一致 |

## 会话与工作区

| 命令 | 用途 |
|---|---|
| `close session` | 会话操作：list、show、new、rename、pin、unpin、delete、truncate、fork、revert、archive、unarchive、search、deliverables、log、telemetry、replay、recover |
| `close export` | 把会话导出为 JSON 或 Markdown（GUI 命令面板与会话菜单通过 `GET /api/sessions/{id}/export` 提供同样的导出） |
| `close files` | 浏览工作区文件树 |
| `close attach` | 通过端口/令牌/pid 连接到运行中的应用 |
| `close app` | 打开或聚焦桌面应用 |
| `close memory list\|add\|search\|remove` | 长期记忆存储（add/remove 为本地写入；search 为跨作用域的词法检索） |

## 扩展、自动化与 Close

| 命令 | 用途 |
|---|---|
| `close mcp` | 运行 MCP 服务（`serve`）或管理已配置的 MCP 服务：list、add、remove、enable、disable、probe、tool（list/enable/disable）、resources |
| `close plugin` | 管理 WASM 插件与签名：add、install、list、remove、info、keygen、sign、search、detail、update、enable、disable、source、status |
| `close skill` | 列出、查看与校验 `SKILL.md` 技能包 |
| `close evolve` | 演示动态工具的 编译 → 缓存 → 复用 |
| `close tasks` | 其他会话中的任务 |
| `close advisor` | 配置或咨询顾问模型 |
| `close update status\|download\|cancel\|check\|install\|sign` | 查看运行中应用的更新状态、开始/取消下载、检查发布源、安装已暂存的包或签名清单 |
| `close item` | 旧 Close items（仅兼容；由 Atelier 取代）：list、show、new、dispatch [--wait]（应用未运行时走本地运行时）、cancel（停止单个任务）、stop-all（统一暂停）、status（todo/in_progress/done） |
| `close close [goal]` | 旧 Close 对话（仅兼容；由 Atelier 取代）：`--new` 新建、`--wait` 打印最终回答、`--status` 打印 item、tasks、结果与 brief |
| `close super <goal>` | Atelier（正式本地自治/编排模式，P0–P5）：Frame → Forge → Prove → Land → Distill，带持久账本、可执行验收检查、独立验官与有界反例修复；`--json` 输出任务记录，`--no-verify` 跳过验官，`--rework N` 限制修复轮数，`--resume` 继续未完成的使命（与重跑同一目标等价），`--max-parallel`、`--slice-tokens`、`--approve-risk`、`--offline`、`--pause`、`--stop` |
| `close mission new <goal> --contracts FILE` | 用显式 JSON 契约创建 Atelier 使命（`--contracts -` 读标准输入；`--workspace DIR`、`--max-tokens`、`--max-checks`、`--wall-secs`、`--json`）；`close super "<goal>"` 会继续该使命并执行契约 |
| `close mission list\|show\|dag\|deliverables\|approve\|read\|events\|pause\|resume\|stop\|promotions` | Atelier 使命视图与控制（只看账本，无需 GUI）：list、完整 show（DAG/证据/预算/回执）、DAG 视图、交付物/结果、风险审批、有界 read、events、pause/resume/stop、记忆晋升队列 |
| `close schedule` | 定时任务：list、view、create、edit、delete、run、tick、history |
| `close goal` | 持久目标：show、create、edit、pause、resume、complete、block、clear、drive |
| `close team` | 共享任务板：enable、disable、list、create、show、update、claim、complete、release、reopen、delete |
| `close workflow` | 声明式工作流 DAG：list、show、save、delete、run、runs、ralph |
| `close automation [schedules\|goals\|team\|workflows\|webhooks] [--json]` | 汇总查看定时任务、目标、团队任务、工作流与 webhook |
| `close webhook` | Webhook 规则：create、edit、delete、test、trigger、notifications、read、list |
| `close serve` | 本地 TCP 守护进程（close-app-server 协议 1.2、`serve.db` 队列、健康检查端点） |
| `close sdk` | 面向 TS/Python SDK 的 stdio NDJSON JSON-RPC 2.0 宿主 |
| `close acp` | stdio 上的 ACP agent |
| `close web` | 浏览器 UI，带 Host 围栏、可信主机与可选 TLS |
| `close auth status\|set\|migrate\|retry` | 本地凭据引用（`env:` / `keyring:` / `file:`）；把明文 key 迁入钥匙串或重试钥匙串读取 |
| `close services` | 服务注册表、插件生命周期状态、配置层与配置热重载 |
| `close office convert\|render\|recalculate` | Office 文档转换 / 预览渲染 / 表格重算（隐藏维护命令） |
| `close profile` | 查看或重载 profile / bundle / patch 配置（隐藏） |
| `close hooks list` | 列出工作区加载的 hooks（settings-json / hooks-json 形状 hooks 兼容；隐藏） |
| `close im` | 本地 IM 桥接状态/操作（隐藏） |
| `close subagents` | 外部子 agent 适配器与状态（隐藏） |

## 输出与退出码

- 支持的命令用 `--json` 打印机器可读 JSON。
- 退出码 0 表示成功，1 表示操作失败，2 表示用法错误（包括没有 TTY 的裸 `close`）。
- 错误写入 stderr；数据写入 stdout。
