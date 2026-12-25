# benchmarks/ — capability and performance gates

These benchmarks exist to keep the user-facing paths honest. They are not
micro-optimizations of internal functions: each directory measures one path a
person actually uses and checks both that it still works (capability) and that
it stays within its reviewed wall-clock budget (performance).

## Layout

- One directory per measured path; the 13 directories mirror the user paths
  agent-runtime benchmarks (first request, session open, session corpus,
  conversation fold, long-session browser, tool-history browser, user text,
  terminal I/O, agent continuation, active-stream reconnect, web startup,
  historical image, rightbar drag).
- Each directory owns `bench.py`, `README.md`, `README.zh.md` and
  `README.i18n.yaml`. `bench.py` exposes `run(ctx)` and returns capability,
  samples and metrics.
- `support/harness.py` launches the real `close` CLI and `close-gui` server
  against a private temporary `CLOSE_CODE_HOME` / `CLOSE_CODE_DATA_DIR` and
  synthesizes fixed session corpora (no recorded user data, no network).
- `run.py` is the only entry point. `budgets.json` holds the reviewed median
  ceilings and minimum sample counts. `--self-test` checks the structure and
  statistics without needing a compiled binary.

## Running

```bash
cargo build -p close-cli -p close-gui
python3 benchmarks/run.py --self-test
python3 benchmarks/run.py --profile ci --json benchmarks/report.json --html benchmarks/report.html
```

Use `--binary` when the binary lives under a shared `CARGO_TARGET_DIR`, and
`CLOSE_BENCH_BUDGET_SCALE` on a slower runner. A failing budget or capability
exits non-zero; CI uploads the JSON and HTML reports as artifacts.

## Rules

- Never use recorded sessions, real `~/.close-code` data or network services.
- Change a budget only with a measured before/after and a note in the commit.
- New cases add a directory, a `bench.py`, both READMEs and a `budgets.json`
  entry; `run.py --self-test` lists the exact required matrix.
