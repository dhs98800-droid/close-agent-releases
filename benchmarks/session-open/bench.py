"""Open one stored conversation through the real CLI JSON reader."""
import json

MESSAGES = [
    "benchmark open user message %02d about read_file and notes.txt" % i
    if i % 2 == 0
    else "benchmark open assistant answer %02d" % i
    for i in range(12)
]


def run(ctx):
    sid = ctx.seed_session("bench session-open", MESSAGES)
    samples, cp = ctx.measure_cli(["session", "show", sid, "--json"], iters=ctx.iters(5))
    n = -1
    if cp.returncode == 0:
        try:
            data = json.loads(cp.stdout)
            n = len(data) if isinstance(data, list) else len(data.get("messages", []))
        except Exception:
            n = -1
    ok = cp.returncode == 0 and n == len(MESSAGES)
    return {
        "capability": ok,
        "capability_detail": "opened session with %d messages" % n if ok else "session show returned codes=%s messages=%s" % (cp.returncode, n),
        "samples_ms": samples,
        "metrics": {"messages": n},
        "unit": "close session show <id> --json",
    }
