# 右栏拖拽浏览 基准

## 测量路径

提供实现拖拽与缩放的 workspace（右侧面板）资产。

## 负载

启动 close-gui，每个样本抓取 workspace.js、workspace.css 与 ws-tabs.js。

## 能力检查

三个资产都返回 200，且内容仍包含拖拽钩子（JS/CSS 中的 drag 与标签模型中的 ws 标记）。

## 预算

ci 档中位墙钟上限：1500 ms；至少需要 5 个样本。较慢的机器可用 CLOSE_BENCH_BUDGET_SCALE 调整上限。

## reference 对应项

agent-runtime benchmarks/rightbar-drag-browser。
