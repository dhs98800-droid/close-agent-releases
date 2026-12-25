# Historical image benchmark

## Measured path

Uploading a PNG through the real attachment pipeline (POST /api/upload).

## Workload

Starts close-gui, creates a session through the CLI, uploads a fixed 1x1 transparent PNG with multipart and times the request.

## Capability check

HTTP 200 with ok=true and exactly one stored file whose mime is image/png and path ends in .png.

## Budget

Median wall-clock ceiling: 3000 ms in the ci profile; at least 3 samples are required. Override the ceiling for slower runners with CLOSE_BENCH_BUDGET_SCALE.

## reference counterpart

agent-runtime benchmarks/historical-image.
