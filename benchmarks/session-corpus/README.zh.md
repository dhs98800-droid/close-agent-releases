# 会话语料库 基准

## 测量路径

通过 close session list --json 列出合成的多会话语料库。

## 负载

构建带缓存的会话语料库（ci 档 40 个、quick 档 12 个、full 档 80 个，每个含两条消息），然后计时列表操作。

## 能力检查

JSON 列表至少包含为语料库创建的每个会话 id。

## 预算

ci 档中位墙钟上限：2500 ms；至少需要 5 个样本。较慢的机器可用 CLOSE_BENCH_BUDGET_SCALE 调整上限。

## reference 对应项

agent-runtime benchmarks/session-corpus。
