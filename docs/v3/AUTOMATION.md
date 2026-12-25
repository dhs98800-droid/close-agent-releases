# v3.2 自动化入口与协议（对照 reference cli / sdk / acp / web）

本版把「入口与协议」维度补齐到可脚本化、可常驻、可跨语言驱动；模型层保持**通用框架**：
OpenAI-compatible / Anthropic / Gemini 三种通用 wire + 自定义 gateway（统一配置、
统一凭据引用、统一能力探测），不设任何厂商专属通道或云账号登录。

## 1. `close ask` 自动化旗标

| 旗标 | 语义 |
|---|---|
| `--json` | stdout 输出 newline-delimited JSON 运行事件：`run_started`、`text_delta`、`reasoning_delta`、`tool_started`、`tool_finished`、`loop_event`、`model_retry`、`run_finished`（含 answer/status/usage/session_id/turn_id/structured） |
| `--output-schema <json-or-path>` | 用 JSON Schema 子集校验最终回答（type/enum/const/properties/required/additionalProperties/items/min*/max*/pattern/anyOf/oneOf/allOf/not）。校验失败自动带错误做**一次**修复重试；成功时 stdout 只打印结构化 JSON（配 `--json` 时在 `run_finished.structured`） |
| `-C, --cd <dir>` | 切换工作目录（同时作为 sandbox workspace 与工具相对路径根） |
| `--sandbox read-only\|workspace\|danger` | 单次运行沙箱档位（非法值报错，不静默降级） |
| `--permission-mode read-only\|workspace-write\|danger-full-access` | reference 兼容权限预设：映射 sandbox + intercept |
| `--approval-policy ask\|never` | 覆盖审批策略（ask=smart，never=off） |
| `--profile <name>` | 选择 `[[profiles]]` 条目（与 `--provider` 互斥校验） |
| `--session-id` | `--session` 的别名；续写同一会话并持久化消息/工具行 |
| `--add-dir <dir>` | 单次运行追加允许目录（可重复） |

沿用既有 `--wire / --base-url / --model / --reasoning / --trace / --provider mock`。

## 2. `close serve` 常驻守护进程（close-app-server 1.2）

- 同一 TCP 端口：NDJSON 协议帧 + HTTP `GET /healthz`、`/readyz`、`/version`（不泄露令牌）。
- 鉴权边界：连接必须先发 `authenticate {token}`，再 `hello`；令牌来自 `serve.json`（0600）、
  `CLOSE_SERVE_TOKEN` 或 `--token-file`；连续 3 次失败断开连接；健康检查不需要令牌。
- 协议 1.2 新消息：client `authenticate` / `ping` / `create_session` / `submit_turn` /
  `list_sessions`；server `pong` / `session_created` / `session_list`。
- 持久化：`<state>/serve.db`（SQLite）保存会话 cwd、回合状态/队列、每回合事件日志。
  同会话 FIFO 排队；重启后 queued 回合自动续跑，被杀时 running 的回合恢复写入
  `error{code:"daemon_restart"}` + `turn_finished{reason:"error"}`。
- `resume {turn_id, from_seq}` 重放 seq > from_seq 的持久事件并订阅后续实时事件；
  `cancel_turn` 取消排队或运行中的回合；`shutdown` 优雅退出并清理 `serve.json`。
- 审批：smart intercept 触发时下发 `approval_request`，客户端用 `approval_response` 一次性回答。

## 3. SDK：`close sdk` + TS/Python 客户端

- stdio NDJSON JSON-RPC 2.0；方法：`initialize`、`session/prompt`、`session/query`、
  `session/resume`、`session/wait`、`session/working-directory/get|set`、`shutdown`。
- 通知：`session.event`、`session.status`、`session.query.completed`、`user-question.cancelled`；
  server→client 请求：`approval/request`、`user-question/ask`。
- 原生斜杠命令：`/help`、`/status`、`/model [name]`、`/cwd [path]`（`session/query` 返回
  `{kind:"command", execution:{commandId, result:{kind, text}}}`，并广播 `command/run|done`）。
- Python SDK（纯标准库，3.9+）：`sdk/python/src/close_sdk`，测试 `sdk/python/tests/test_sdk.py`。
- TypeScript SDK（ESM strict）：`sdk/ts/src/{protocol,client,api,index}.ts`。

## 4. ACP：`close acp`

- 方法：`initialize`、`authenticate`、`session/new`、`session/list`、`session/resume`、
  `session/close`、`session/set_config_option`、`session/prompt`；通知 `session/cancel`。
- `session/update`：`agent_message_chunk`、`agent_thought_chunk`、`tool_call`、
  `tool_call_update`；审批走 `session/request_permission`（one-shot allow-once / reject-once）。
- 会话 cwd 记录在 `close.db.session_meta`，供 `session/list` / `session/resume` 跨进程使用；
  prompt 并发互斥、取消返回 `stopReason:"cancelled"`。

## 5. Web：`close web`

- 复用桌面端同一 axum 后端 / SQLite / 运行时 worker；参数：`--host`（拒绝通配符，必须是具体
  本地 IP）、`--port`（0 由系统选择）、`--no-open`、`--public-url`（仅展示，不授予信任）、
  `--trusted-host`（可重复）、`--tls-cert/--tls-key`（rustls，必须成对）。
- `/api/*` 与 `/events` 增加 Host 围栏：loopback 始终允许，其它 authority 必须匹配
  `--trusted-host`；`/healthz`、`/readyz` 公共探针；`/api/web/info` 需 Bearer 令牌。
- 新增独立脚本 `close-gui/web/web-standalone.js`：浏览器形态状态徽章 + `window.CloseWeb`。

## 6. 通用凭据 seam 与 provider 适配

- `close-core/src/credentials.rs`：引用语法 `env:NAME` / `keyring:<id>` / `file:<path>` /
  裸环境变量名；`Debug` 永不打印密文；支持 `${VAR}` 头部模板展开。
- 配置 `api_key_ref` 在加载时解析上述引用；`close auth set <id> --value-stdin|--value-file`
  把 key 写入凭据存储并打印 `keyring:<id>` 引用；`close auth status [--json]` 只报
  存储类型与环境变量是否设置。
- provider：OpenAI-compatible、Anthropic、Gemini 同一套构造/凭据/能力路径；`[[gateways]]`
  声明自定义 OpenAI-compatible gateway（path / auth_header / auth_prefix / api_key_env /
  headers 模板 / models_path），profile 用 `wire_api="gateway"` 引用。
- 明确**不包含**：任何云账号/登录/OAuth、云同步/存储/托管、云厂商专属适配（如 Azure/Vertex）、
  依赖云服务的插件市场/探测或厂商专属特化；所有模型同样走通用
  OpenAI-compatible / Anthropic / Gemini wire。
