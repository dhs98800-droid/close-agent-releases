# 会话打开 基准

## 测量路径

通过真实 CLI 读取器打开一个已存储的会话（close session show --json）。

## 负载

种入一个包含 12 条合成消息的会话（按产品 schema 写入数据行与 FTS 条目），并重复打开它。

## 能力检查

命令退出码为 0，并返回包含全部 12 条消息的 JSON。

## 预算

ci 档中位墙钟上限：2000 ms；至少需要 5 个样本。较慢的机器可用 CLOSE_BENCH_BUDGET_SCALE 调整上限。

## reference 对应项

agent-runtime benchmarks/session-open。
