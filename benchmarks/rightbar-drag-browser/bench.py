"""Serve the workspace (right panel) assets that implement drag/resize."""
import time
from support import harness

PATHS = ["/workspace.js", "/workspace.css", "/ws-tabs.js"]


def run(ctx):
    srv = ctx.start_gui()
    try:
        samples = []
        ok = True
        detail = ""
        bufs = {}
        for i in range(ctx.iters(5)):
            t0 = time.perf_counter()
            bufs = {}
            for p in PATHS:
                st, _, b = harness.http_request(srv.base_url + p, timeout=10)
                bufs[p] = b
                if st != 200 or not b:
                    ok = False
                    detail = "%s returned HTTP %s" % (p, st)
            samples.append(round((time.perf_counter() - t0) * 1000.0, 3))
        if ok:
            if (
                b"drag" not in bufs.get("/workspace.js", b"")
                or b"drag" not in bufs.get("/workspace.css", b"")
                or b"ws" not in bufs.get("/ws-tabs.js", b"")
            ):
                ok = False
                detail = "workspace panel drag hooks missing from served assets"
    finally:
        srv.stop()
    return {
        "capability": ok,
        "capability_detail": detail or "served workspace panel JS/CSS/tabs with drag hooks",
        "samples_ms": samples,
        "metrics": {"assets": len(PATHS), "bytes": sum(len(v) for v in bufs.values())},
        "unit": "GET workspace.js + workspace.css + ws-tabs.js",
    }
