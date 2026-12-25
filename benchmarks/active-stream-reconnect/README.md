# Active stream reconnect benchmark

## Measured path

Repeated fresh-connection requests against the local close-gui server after abrupt closes.

## Workload

Starts a real close-gui server with an isolated home, issues GET / with Connection: close for each sample, then one more request to prove the listener survived.

## Capability check

Every response is HTTP 200 with the embedded index title and the final request succeeds.

## Budget

Median wall-clock ceiling: 2000 ms in the ci profile; at least 5 samples are required. Override the ceiling for slower runners with CLOSE_BENCH_BUDGET_SCALE.

## reference counterpart

agent-runtime benchmarks/active-stream-reconnect.
