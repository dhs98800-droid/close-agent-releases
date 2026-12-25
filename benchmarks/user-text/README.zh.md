# 用户文本 基准

## 测量路径

对真实 close-core 源码生成仓库地图：代码库的摄入与紧凑摘要。

## 负载

运行 close map --dir close-core/src --json 三次并记录墙钟耗时。

## 能力检查

JSON 可解析，报告至少 50 个文件，并包含非空的地图字符串。

## 预算

ci 档中位墙钟上限：6000 ms；至少需要 3 个样本。较慢的机器可用 CLOSE_BENCH_BUDGET_SCALE 调整上限。

## reference 对应项

agent-runtime benchmarks/user-text。
