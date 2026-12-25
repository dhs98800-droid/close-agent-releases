# Close Agent 基准

本目录保存 Close Agent 用户路径的能力基准与性能基准。每个子目录通过真实产品
入口——`close` CLI 与本地 `close-gui` HTTP 服务——在私有临时目录中生成的合成
输入上测量一条路径。

## 矩阵

| 目录 | 测量路径 | reference 对应项 |
|---|---|---|
| `benchmarks/first-request/` | `close` CLI 冷启动（`--version`） | `benchmarks/first-request` |
| `benchmarks/session-open/` | 打开一个已存储会话（`session show --json`） | `benchmarks/session-open` |
| `benchmarks/session-corpus/` | 列出合成会话语料库 | `benchmarks/session-corpus` |
| `benchmarks/conversation-fold/` | 把会话导出为 Markdown | `benchmarks/conversation-fold` |
| `benchmarks/long-session-browser/` | 把长会话导出为 JSON | `benchmarks/long-session-browser` |
| `benchmarks/tool-history-browser/` | 对工具历史做全文搜索 | `benchmarks/tool-history-browser` |
| `benchmarks/user-text/` | 对真实源码生成仓库地图 | `benchmarks/user-text` |
| `benchmarks/terminal-io/` | 渲染共享工具表 | `benchmarks/terminal-io` |
| `benchmarks/agent-continuation/` | 内核启动 + 事件总线自检 | `benchmarks/agent-continuation` |
| `benchmarks/active-stream-reconnect/` | 对 `close-gui` 的新连接请求 | `benchmarks/active-stream-reconnect` |
| `benchmarks/web-startup/` | `close-gui` 冷启动到首个 HTTP 200 | `benchmarks/web-startup` |
| `benchmarks/historical-image/` | 通过 `/api/upload` 上传 PNG | `benchmarks/historical-image` |
| `benchmarks/rightbar-drag-browser/` | 提供 workspace 面板拖拽资产 | `benchmarks/rightbar-drag-browser` |

## 运行

```bash
cargo build -p close-cli -p close-gui
python3 benchmarks/run.py --self-test
python3 benchmarks/run.py --profile ci --json benchmarks/report.json --html benchmarks/report.html
```

当能力检查失败，或用例的中位墙钟耗时超过 `benchmarks/budgets.json` 中已评审的
上限时，`run.py` 返回非 0。报告包含原始样本、min/median/p95、预算与能力详情。

## 驱动

`benchmarks/support/harness.py` 在每次运行的新临时目录中隔离
`CLOSE_CODE_HOME` 与 `CLOSE_CODE_DATA_DIR`，在临时端口启动 `close-gui`，并用
固定常量合成语料库。不会读取真实用户配置、录制会话或网络服务。编写规则见
`benchmarks/AUTHORING.md`。
