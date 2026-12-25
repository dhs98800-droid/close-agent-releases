"""Export a 60-message conversation to Markdown (the transcript fold path)."""
N_DEFAULT = 60


def _messages(n):
    return [
        ("user" if i % 2 == 0 else "assistant",
         "benchmark fold message %03d: %s" % (i, "the quick brown fox jumps over the lazy dog " * 2))
        for i in range(n)
    ]


def run(ctx):
    n = ctx.size(N_DEFAULT, 20, 120)
    sid = ctx.seed_session("bench conversation-fold", _messages(n))
    samples, cp = ctx.measure_cli(["export", "--session", sid, "--format", "md"], iters=ctx.iters(3))
    ok = cp.returncode == 0 and "# Session export" in cp.stdout and ("### #%d " % n) in cp.stdout
    return {
        "capability": ok,
        "capability_detail": "exported %d messages as Markdown (%d bytes)" % (n, len(cp.stdout)) if ok else "export failed or truncated (codes=%s)" % cp.returncode,
        "samples_ms": samples,
        "metrics": {"messages": n, "bytes": len(cp.stdout)},
        "unit": "close export --format md (%d messages)" % n,
    }
