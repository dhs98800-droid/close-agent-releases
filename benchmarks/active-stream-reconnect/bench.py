"""Repeated HTTP GETs to the local server with abrupt connection close."""
import time
from support import harness


def run(ctx):
    srv = ctx.start_gui()
    try:
        samples = []
        ok = True
        detail = ""
        total = 0
        iters = ctx.iters(5)
        for i in range(iters):
            t0 = time.perf_counter()
            st, _, body = harness.http_request(srv.base_url + "/", headers={"Connection": "close"}, timeout=10)
            samples.append(round((time.perf_counter() - t0) * 1000.0, 3))
            total += len(body)
            if st != 200 or b"<title>Close Agent</title>" not in body:
                ok = False
                detail = "request %d returned HTTP %s" % (i, st)
        # one more request after the abrupt closes proves the listener survived
        st, _, body = harness.http_request(srv.base_url + "/", headers={"Connection": "close"}, timeout=10)
        if st != 200 or not body:
            ok = False
            detail = "listener did not survive abrupt closes (HTTP %s)" % st
    finally:
        srv.stop()
    return {
        "capability": ok,
        "capability_detail": detail or "served %d fresh-connection requests and stayed healthy" % (iters + 1),
        "samples_ms": samples,
        "metrics": {"requests": iters + 1, "bytes": total},
        "unit": "GET / with Connection: close on close-gui",
    }
