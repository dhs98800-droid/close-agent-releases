# 会话折叠 基准

## 测量路径

把会话导出为 Markdown：transcript 组装与消息历史折叠。

## 负载

种入 60 条合成消息（quick 档 20 条、full 档 120 条），重复运行 close export --format md。

## 能力检查

Markdown 导出包含会话头与最后一条带编号的消息。

## 预算

ci 档中位墙钟上限：2500 ms；至少需要 3 个样本。较慢的机器可用 CLOSE_BENCH_BUDGET_SCALE 调整上限。

## reference 对应项

agent-runtime benchmarks/conversation-fold。
