# 历史图片 基准

## 测量路径

通过真实附件管线上传 PNG（POST /api/upload）。

## 负载

启动 close-gui，通过 CLI 创建会话，以 multipart 上传固定的 1x1 透明 PNG 并计时请求。

## 能力检查

HTTP 200，ok=true，且恰好存储一个 mime 为 image/png、路径以 .png 结尾的文件。

## 预算

ci 档中位墙钟上限：3000 ms；至少需要 3 个样本。较慢的机器可用 CLOSE_BENCH_BUDGET_SCALE 调整上限。

## reference 对应项

agent-runtime benchmarks/historical-image。
