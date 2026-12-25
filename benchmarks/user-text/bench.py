"""Repository map over real sources: the text-ingestion user path."""
import json


def run(ctx):
    target = ctx.repo_root / "close-core" / "src"
    samples, cp = ctx.measure_cli(["map", "--dir", str(target), "--json"], iters=ctx.iters(3), timeout=180)
    files = chars = 0
    ok_parse = False
    if cp.returncode == 0:
        try:
            data = json.loads(cp.stdout)
            files = int(data.get("files", 0))
            chars = int(data.get("chars", 0))
            ok_parse = isinstance(data.get("map"), str) and len(data["map"]) > 0
        except Exception:
            ok_parse = False
    ok = cp.returncode == 0 and ok_parse and files >= 50 and chars > 0
    return {
        "capability": ok,
        "capability_detail": "mapped %d files (%d chars)" % (files, chars) if ok else "map failed (codes=%s parsed=%s files=%s)" % (cp.returncode, ok_parse, files),
        "samples_ms": samples,
        "metrics": {"files": files, "chars": chars},
        "unit": "close map --dir close-core/src --json",
    }
