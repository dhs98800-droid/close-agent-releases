# 首次请求 基准

## 测量路径

close CLI 二进制的冷启动：进程启动、默认配置加载与版本输出。

## 负载

在隔离的基准 home 中多次运行 close --version，记录每次样本的墙钟耗时。目录中没有配置文件，因此二进制走内置默认值。

## 能力检查

退出码为 0，且 stdout 报告 Cargo.toml 中的工作区版本。版本不一致或启动失败都会让该用例失败。

## 预算

ci 档中位墙钟上限：2500 ms；至少需要 5 个样本。较慢的机器可用 CLOSE_BENCH_BUDGET_SCALE 调整上限。

## reference 对应项

agent-runtime benchmarks/first-request。
