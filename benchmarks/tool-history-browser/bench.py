"""Full-text search across synthetic tool history through the real FTS path."""
import json

N_DEFAULT = 120


def _messages(n):
    out = []
    for i in range(n):
        if i % 3 == 0:
            out.append(("user", "tool history %03d: run_shell cargo test --workspace --all-targets" % i))
        elif i % 3 == 1:
            out.append(("assistant", "tool history %03d: read_file src/lib.rs lines 1-40 then run_shell check" % i))
        else:
            out.append(("assistant", "tool history %03d: grep_files needle in tree" % i))
    return out


def run(ctx):
    n = ctx.size(N_DEFAULT, 40, 200)
    ctx.seed_session("bench tool-history-browser", _messages(n))
    samples, cp = ctx.measure_cli(["session", "search", "run_shell", "--json"], iters=ctx.iters(3))
    hits = 0
    ok_parse = False
    if cp.returncode == 0:
        try:
            data = json.loads(cp.stdout)
            ok_parse = True
            groups = data.get("content_groups") or []
            hits = sum(int(g.get("hit_count", 0)) for g in groups)
        except Exception:
            ok_parse = False
    ok = cp.returncode == 0 and ok_parse and hits > 0
    return {
        "capability": ok,
        "capability_detail": "search found %d content hit(s)" % hits if ok else "search failed (codes=%s parsed=%s)" % (cp.returncode, ok_parse),
        "samples_ms": samples,
        "metrics": {"messages": n, "hits": hits},
        "unit": "close session search run_shell --json",
    }
