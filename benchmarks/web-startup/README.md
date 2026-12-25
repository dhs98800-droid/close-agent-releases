# Web startup benchmark

## Measured path

Cold start of close-gui until the embedded web UI and locale assets are served.

## Workload

Spawns fresh close-gui processes (2 in ci, 1 quick, 3 full), times until the first HTTP 200 on /, then fetches the index and locale assets.

## Capability check

The index contains the Close Agent title and /, /app-core.js, /i18n-core.js, /i18n-ja.js, /i18n-ko.js, /i18n-ru.js all return 200 with content.

## Budget

Median wall-clock ceiling: 8000 ms in the ci profile; at least 2 samples are required. Override the ceiling for slower runners with CLOSE_BENCH_BUDGET_SCALE.

## reference counterpart

agent-runtime benchmarks/web-startup.
