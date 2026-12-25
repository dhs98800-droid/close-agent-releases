# 活动流重连 基准

## 测量路径

本地 close-gui 服务在连接被 abrupt 关闭后持续处理新的连接请求。

## 负载

以隔离 home 启动真实 close-gui 服务，每个样本用 Connection: close 发起 GET /，最后再发一次请求证明监听器仍存活。

## 能力检查

每次响应都是 HTTP 200 且包含内嵌首页标题，最后一次请求也成功。

## 预算

ci 档中位墙钟上限：2000 ms；至少需要 5 个样本。较慢的机器可用 CLOSE_BENCH_BUDGET_SCALE 调整上限。

## reference 对应项

agent-runtime benchmarks/active-stream-reconnect。
