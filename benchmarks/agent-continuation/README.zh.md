# Agent 续跑 基准

## 测量路径

通过 close self-test 完成内核启动与事件总线往返（续跑/健康路径）。

## 负载

在隔离的数据目录中重复运行 close self-test --no-color。

## 能力检查

退出码为 0，存在内核任务计数与事件总线 pong 载荷。

## 预算

ci 档中位墙钟上限：2500 ms；至少需要 4 个样本。较慢的机器可用 CLOSE_BENCH_BUDGET_SCALE 调整上限。

## reference 对应项

agent-runtime benchmarks/agent-continuation。
