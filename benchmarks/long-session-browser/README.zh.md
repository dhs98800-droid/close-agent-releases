# 长会话浏览 基准

## 测量路径

以结构化 JSON 读取长会话（close export --format json）。

## 负载

种入 400 条合成消息（quick 档 120 条、full 档 600 条）并导出 JSON；校验解析出的消息数量。

## 能力检查

导出是合法 JSON，且消息数量与种入数量完全一致。

## 预算

ci 档中位墙钟上限：4000 ms；至少需要 3 个样本。较慢的机器可用 CLOSE_BENCH_BUDGET_SCALE 调整上限。

## reference 对应项

agent-runtime benchmarks/long-session-browser。
