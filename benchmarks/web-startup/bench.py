"""Cold close-gui start until the embedded UI is served."""
import time
from support import harness

ASSETS = ["/", "/app-core.js", "/i18n-core.js", "/i18n-ja.js", "/i18n-ko.js", "/i18n-ru.js"]


def run(ctx):
    if not ctx.gui_binary.is_file():
        raise FileNotFoundError(
            "close-gui binary not found at %s; build it with cargo build -p close-gui" % ctx.gui_binary
        )
    runs = ctx.size(2, 1, 3)
    samples = []
    ok = True
    detail = ""
    served = 0
    for i in range(runs):
        t0 = time.perf_counter()
        srv = ctx.start_gui()
        samples.append(round((time.perf_counter() - t0) * 1000.0, 3))
        try:
            for path in ASSETS:
                st, _, body = harness.http_request(srv.base_url + path, timeout=10)
                served += len(body)
                if st != 200 or not body:
                    ok = False
                    detail = "%s returned HTTP %s" % (path, st)
            _, _, index = harness.http_request(srv.base_url + "/", timeout=10)
            if b"<title>Close Agent</title>" not in index:
                ok = False
                detail = "index title missing"
        finally:
            srv.stop()
    return {
        "capability": ok,
        "capability_detail": detail or "cold start served index + embedded locale assets (%d bytes)" % served,
        "samples_ms": samples,
        "metrics": {"runs": runs, "bytes_served": served},
        "unit": "close-gui cold start to first HTTP 200",
    }
