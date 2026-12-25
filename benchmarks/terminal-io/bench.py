"""Render the shared tool table to the terminal (ANSI-free)."""

def run(ctx):
    samples, cp = ctx.measure_cli(["tools", "--no-color"], iters=ctx.iters(5))
    lines = cp.stdout.count("\n")
    ok = cp.returncode == 0 and "read_file" in cp.stdout and "run_shell" in cp.stdout and lines >= 20
    return {
        "capability": ok,
        "capability_detail": "rendered %d lines of tool table" % lines if ok else "tool table missing markers (codes=%s lines=%s)" % (cp.returncode, lines),
        "samples_ms": samples,
        "metrics": {"lines": lines, "bytes": len(cp.stdout)},
        "unit": "close tools --no-color",
    }
