"""Upload a PNG through the real attachment pipeline (POST /api/upload)."""
import json
import time
from support import harness


def run(ctx):
    srv = ctx.start_gui()
    sid = ctx.new_session("bench historical-image")
    body, ctype = harness.multipart_body("file", "history.png", "image/png", harness.tiny_png())
    samples = []
    ok = True
    detail = ""
    try:
        for i in range(ctx.iters(3)):
            t0 = time.perf_counter()
            st, _, resp = harness.http_request(
                srv.base_url + "/api/upload?session_id=" + sid,
                headers={"Authorization": srv.auth()["Authorization"], "Content-Type": ctype},
                data=body,
                timeout=15,
            )
            samples.append(round((time.perf_counter() - t0) * 1000.0, 3))
            try:
                data = json.loads(resp.decode("utf-8"))
            except Exception:
                data = {}
            files = data.get("files", [])
            if (
                st != 200
                or not data.get("ok")
                or len(files) != 1
                or files[0].get("mime") != "image/png"
                or not str(files[0].get("path", "")).endswith(".png")
            ):
                ok = False
                detail = "bad upload response: HTTP %s %r" % (st, resp[:120])
                break
    finally:
        srv.stop()
    return {
        "capability": ok,
        "capability_detail": detail or "upload stored one PNG attachment under the session directory",
        "samples_ms": samples,
        "metrics": {"bytes_in": len(body)},
        "unit": "POST /api/upload (image/png, multipart)",
    }
