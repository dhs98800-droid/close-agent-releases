# Close Agent benchmarks

This directory holds capability and performance benchmarks for the user-facing
paths of Close Agent. Each subdirectory measures one path through real product
entry points — the `close` CLI and the local `close-gui` HTTP server — on
synthetic inputs created in a private temporary directory.

## Matrix

| Directory | Measured path | reference counterpart |
|---|---|---|
| `benchmarks/first-request/` | Cold `close` CLI start (`--version`) | `benchmarks/first-request` |
| `benchmarks/session-open/` | Open one stored session (`session show --json`) | `benchmarks/session-open` |
| `benchmarks/session-corpus/` | List a synthetic session corpus | `benchmarks/session-corpus` |
| `benchmarks/conversation-fold/` | Export a conversation to Markdown | `benchmarks/conversation-fold` |
| `benchmarks/long-session-browser/` | Export a long conversation to JSON | `benchmarks/long-session-browser` |
| `benchmarks/tool-history-browser/` | Full-text search over tool history | `benchmarks/tool-history-browser` |
| `benchmarks/user-text/` | Repository map over real sources | `benchmarks/user-text` |
| `benchmarks/terminal-io/` | Render the shared tool table | `benchmarks/terminal-io` |
| `benchmarks/agent-continuation/` | Kernel boot + event-bus self-test | `benchmarks/agent-continuation` |
| `benchmarks/active-stream-reconnect/` | Fresh-connection requests to `close-gui` | `benchmarks/active-stream-reconnect` |
| `benchmarks/web-startup/` | Cold `close-gui` start to first HTTP 200 | `benchmarks/web-startup` |
| `benchmarks/historical-image/` | PNG upload through `/api/upload` | `benchmarks/historical-image` |
| `benchmarks/rightbar-drag-browser/` | Serve workspace panel drag assets | `benchmarks/rightbar-drag-browser` |

## Running

```bash
cargo build -p close-cli -p close-gui
python3 benchmarks/run.py --self-test
python3 benchmarks/run.py --profile ci --json benchmarks/report.json --html benchmarks/report.html
```

`run.py` exits non-zero when a capability check fails or a case's median
wall-clock time exceeds its reviewed ceiling in `benchmarks/budgets.json`.
Reports include raw samples, min/median/p95, budgets and capability details.

## Harness

`benchmarks/support/harness.py` isolates `CLOSE_CODE_HOME` and
`CLOSE_CODE_DATA_DIR` in a fresh temp directory per run, starts
`close-gui` on an ephemeral port, and synthesizes corpora from fixed constants.
Nothing reads a real user profile, recorded session or network service. See
`benchmarks/AUTHORING.md` for the authoring rules.
