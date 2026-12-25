# scripts/qa — local diagnostic probes

These three self-contained probes reproduce the measurements that decided the
3.0 defects. Each prints a verdict instead of a wall of output. Every one of
them:

- builds nothing (run `cargo build --workspace --bins` first),
- isolates through the `App` harness in `scripts/smoke.py`, which sets
  `CLOSE_CODE_DATA_DIR`, `CLOSE_CODE_HOME` and `CLOSE_CODE_KEYRING=memory`, so
  your real `~/.close-code` and the login keychain are never read or written,
- picks free ports (`free_port()`), so a real instance on 8787 is never touched,
- prints `OK  ` / `RED ` per check and exits 1 if anything is red.

Common arguments: `--root DIR` (scratch space, default under `/tmp`),
`--scenario` / `--status` (which case), `--out DIR` (where the JSON goes).
Dependencies: python3 stdlib only, `target/debug/close-gui`, and Chrome for the
fps probe (`CLOSE_CHROME_BIN` or the path `scripts/cdp.py` already uses).

## d13_probe.py — the sidebar at 10,000 conversations (D-13 / R14-C)

```
cargo build --workspace --bins
python3 scripts/qa/d13_probe.py                    # 10,000 sessions, 40 pages
python3 scripts/qa/d13_probe.py --sessions 2000 --pages 20 --out /tmp/d13
```

It creates the database once on an isolated data dir, seeds N sessions (and one
message each) straight into SQLite, loads pages by scrolling the way a user does,
then measures 1.5 s of scrolling and one search. Expected output:

```
OK   scroll fps 58.7 (>= 50)
OK   worst frame 16.4 ms (< 33)
OK   search 41 ms (< 100)
   dom rows while scrolling: 51, list height 300012 px
```

The thresholds ARE the R14-C criteria (>= 50 fps, worst frame < 33 ms, search <
100 ms); the JSON written to `--out/d13.json` carries the raw numbers.

## b4_probe.py — a turn whose only outcome is a failed tool (D-01 / R14-A)

```
python3 scripts/qa/b4_probe.py                     # both scenarios
python3 scripts/qa/b4_probe.py --scenario readonly
python3 scripts/qa/b4_probe.py --scenario sandbox --root /tmp/close-qa-b4
```

A local model stub asks for ONE `write_file` and then claims `[DONE]`. The two
scenarios make that write fail in the two ways QA used: a `0500` directory, and
a path outside the workspace roots (the sandbox refuses it). Expected output:

```
- readonly: outcome rows=1, stub requests=2
   history: [turn-outcome]{"type":"turn_outcome","terminal":"failed","stage":"tool",...}
   log:     turn outcome settled terminal=Failed { stage: "tool", .. } files=0 commands=0 ...
OK   readonly
OK   sandbox
```

It asserts four things per scenario: the persisted row says `failed` in stage
`tool`, the settle line in the app log says `terminal=Failed`, the evidence has
`failures=1` with `files=0 commands=0`, and no settle line says `terminal=Done`.

## d08_probe.py — how many times one payload is sent (D-08 / R14-B)

```
python3 scripts/qa/d08_probe.py                    # 401, 403, 429, 500
python3 scripts/qa/d08_probe.py --status 401
```

The app talks to a stub that answers one HTTP status and counts arrivals, with
timestamps. Expected output (the app runs with `CLOSE_OPENAI_MAX_RETRIES=2`):

```
OK   401: 1 requests (want 1), gaps ms []
OK   403: 1 requests (want 1), gaps ms []
OK   429: 3 requests (want 3), gaps ms [700, 1400]
OK   500: 3 requests (want 3), gaps ms [700, 1300]
```

401/403 are an authentication refusal: exactly one request, on both the
streaming and the non-streaming path. 429/5xx get `max_retries + 1` requests with
a growing gap. The gaps are printed so the backoff can be read, not assumed.
