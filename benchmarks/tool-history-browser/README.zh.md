# 工具历史浏览 基准

## 测量路径

通过真实 FTS5 引擎对合成工具历史做全文检索。

## 负载

种入 120 条提及 run_shell 与 read_file 的消息（quick 档 40 条、full 档 200 条），运行 close session search run_shell --json。

## 能力检查

搜索退出码为 0，可解析为 JSON，并至少报告一条内容命中。

## 预算

ci 档中位墙钟上限：2500 ms；至少需要 3 个样本。较慢的机器可用 CLOSE_BENCH_BUDGET_SCALE 调整上限。

## reference 对应项

agent-runtime benchmarks/tool-history-browser。
