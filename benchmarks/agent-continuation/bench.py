"""Kernel boot + event bus continuation health through close self-test."""

def run(ctx):
    samples, cp = ctx.measure_cli(["self-test", "--no-color"], iters=ctx.iters(4))
    ok = cp.returncode == 0 and "event bus" in cp.stdout and "kernel tasks" in cp.stdout and "payload=\"pong\"" in cp.stdout
    return {
        "capability": ok,
        "capability_detail": "self-test booted kernel and completed event-bus round trip" if ok else "self-test output missing markers: %r" % cp.stdout[:160],
        "samples_ms": samples,
        "metrics": {"stdout_bytes": len(cp.stdout)},
        "unit": "close self-test --no-color",
    }
