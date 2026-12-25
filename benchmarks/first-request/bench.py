"""Cold CLI start: does the binary launch and report the workspace version?"""
def run(ctx):
    samples, cp = ctx.measure_cli(["--version"], iters=ctx.iters(7))
    version = ctx.workspace_version()
    ok = cp.returncode == 0 and version in cp.stdout and cp.stdout.startswith("close ")
    return {
        "capability": ok,
        "capability_detail": "close --version reports %s" % version if ok else "unexpected version output: %r" % cp.stdout[:120],
        "samples_ms": samples,
        "metrics": {"version": version, "stdout_bytes": len(cp.stdout)},
        "unit": "close --version (cold CLI start)",
    }
