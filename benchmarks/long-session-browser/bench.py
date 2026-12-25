"""Open/export a long conversation as JSON (the long-session read path)."""
import json

N_DEFAULT = 400


def _messages(n):
    body = "long session body segment with read_file run_shell and search history " * 2
    return [("user" if i % 2 == 0 else "assistant", "long-session message %04d: %s" % (i, body)) for i in range(n)]


def run(ctx):
    n = ctx.size(N_DEFAULT, 120, 600)
    sid = ctx.seed_session("bench long-session-browser", _messages(n))
    samples, cp = ctx.measure_cli(["export", "--session", sid, "--format", "json"], iters=ctx.iters(3), timeout=180)
    count = -1
    if cp.returncode == 0:
        try:
            data = json.loads(cp.stdout)
            count = len(data.get("messages", data if isinstance(data, list) else []))
        except Exception:
            count = -1
    ok = cp.returncode == 0 and count == n
    return {
        "capability": ok,
        "capability_detail": "exported %d messages as JSON (%d bytes)" % (count, len(cp.stdout)) if ok else "long export returned messages=%s codes=%s" % (count, cp.returncode),
        "samples_ms": samples,
        "metrics": {"messages": n, "bytes": len(cp.stdout)},
        "unit": "close export --format json (%d messages)" % n,
    }
