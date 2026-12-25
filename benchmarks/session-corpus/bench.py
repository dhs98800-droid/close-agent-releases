"""List a synthetic multi-session corpus (real SQLite read + formatting)."""
import json


def run(ctx):
    count = ctx.size(40, 12, 80)
    ids = ctx.corpus(count)
    samples, cp = ctx.measure_cli(["session", "list", "--json"], iters=ctx.iters(5))
    rows = []
    if cp.returncode == 0:
        try:
            rows = json.loads(cp.stdout)
        except Exception:
            rows = []
    ok = cp.returncode == 0 and isinstance(rows, list) and len(rows) >= len(ids)
    return {
        "capability": ok,
        "capability_detail": "listed %d sessions (corpus %d)" % (len(rows), len(ids)) if ok else "session list returned %d rows" % len(rows),
        "samples_ms": samples,
        "metrics": {"corpus": len(ids), "rows": len(rows)},
        "unit": "close session list --json on a %d-session corpus" % len(ids),
    }
