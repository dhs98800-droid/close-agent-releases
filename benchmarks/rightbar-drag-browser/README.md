# Right-bar drag browser benchmark

## Measured path

Serving the workspace (right panel) assets that implement drag and resize.

## Workload

Starts close-gui and fetches workspace.js, workspace.css and ws-tabs.js on each sample.

## Capability check

All three assets return 200 and the served content still carries the drag hooks (drag in JS/CSS and ws markers in the tabs model).

## Budget

Median wall-clock ceiling: 1500 ms in the ci profile; at least 5 samples are required. Override the ceiling for slower runners with CLOSE_BENCH_BUDGET_SCALE.

## reference counterpart

agent-runtime benchmarks/rightbar-drag-browser.
