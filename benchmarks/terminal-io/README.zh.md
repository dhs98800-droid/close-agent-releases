# 终端输入输出 基准

## 测量路径

以无色方式把共享工具表渲染到终端（close tools --no-color）。

## 负载

重复运行 close tools --no-color，检查行数与标记。

## 能力检查

退出码为 0，输出包含 read_file、run_shell，且至少 20 行。

## 预算

ci 档中位墙钟上限：2000 ms；至少需要 5 个样本。较慢的机器可用 CLOSE_BENCH_BUDGET_SCALE 调整上限。

## reference 对应项

agent-runtime benchmarks/terminal-io。
