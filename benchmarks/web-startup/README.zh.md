# Web 启动 基准

## 测量路径

close-gui 冷启动直到内嵌 Web UI 与语言资产可被访问。

## 负载

启动全新的 close-gui 进程（ci 档 2 次、quick 档 1 次、full 档 3 次），计时到 / 首次返回 HTTP 200，并抓取首页与语言资产。

## 能力检查

首页包含 Close Agent 标题，且 /、/app-core.js、/i18n-core.js、/i18n-ja.js、/i18n-ko.js、/i18n-ru.js 均返回 200 且有内容。

## 预算

ci 档中位墙钟上限：8000 ms；至少需要 2 个样本。较慢的机器可用 CLOSE_BENCH_BUDGET_SCALE 调整上限。

## reference 对应项

agent-runtime benchmarks/web-startup。
