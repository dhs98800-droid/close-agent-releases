# Conversation fold benchmark

## Measured path

Exporting a conversation to Markdown: transcript assembly and fold of the message history.

## Workload

Seeds 60 synthetic messages (20 quick, 120 full) and runs close export --format md repeatedly.

## Capability check

The Markdown export contains the session header and the last numbered message.

## Budget

Median wall-clock ceiling: 2500 ms in the ci profile; at least 3 samples are required. Override the ceiling for slower runners with CLOSE_BENCH_BUDGET_SCALE.

## reference counterpart

agent-runtime benchmarks/conversation-fold.
