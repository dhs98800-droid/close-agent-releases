#!/bin/sh
# close — launcher installed by Close Agent, on PATH as `close`.
#
# The terminal must never open a window by accident, and the icon must never
# open a terminal. That separation is enforced by WHICH BINARY RUNS, not by
# sniffing tty or argv[0]: this script is only ever the CLI entry point, and it
# resolves the bundle so that moving the .app does not break the command.
#
# Resolution order (same fallbacks as close-cli's resolve_app_bundle):
#   1. $CLOSE_APP_PATH
#   2. $XDG_CONFIG_HOME/close/launcher.json   {"app":"/path/to/Close Agent.app"}
#   3. /Applications/Close Agent.app
#   4. ~/Applications/Close Agent.app
set -eu

APP="${CLOSE_APP_PATH:-}"

# Read the top-level "app" string from a JSON object. python3 handles the full
# JSON grammar when available; the POSIX awk fallback is used otherwise. The
# old sed regex stopped at an escaped quote and mis-parsed paths, so keep the
# escape decoding real. On \uXXXX escapes (or any other failure) the fallback
# yields nothing and resolution continues to the /Applications candidates.
launcher_json_app() {  # <file>
  local state="$1" out=""
  [ -r "$state" ] || return 0
  if command -v python3 >/dev/null 2>&1; then
    out="$(python3 - "$state" <<'PY' 2>/dev/null || true
import json, sys
try:
    with open(sys.argv[1], encoding="utf-8") as fh:
        doc = json.load(fh)
except Exception:
    raise SystemExit(0)
app = doc.get("app") if isinstance(doc, dict) else None
if isinstance(app, str) and app:
    sys.stdout.write(app)
PY
)"
  fi
  if [ -z "$out" ]; then
    out="$(awk '
      function ws(c) { return c == " " || c == "\t" || c == "\r" || c == "\n" }
      { s = s $0 "\n" }
      END {
        n = length(s); depth = 0; i = 1; result = ""
        while (i <= n) {
          c = substr(s, i, 1)
          if (c == "\"") {
            j = i + 1; val = ""; ok = 1
            while (j <= n) {
              d = substr(s, j, 1)
              if (d == "\\") {
                e = substr(s, j + 1, 1)
                if (e == "\"" || e == "\\" || e == "/") val = val e
                else if (e == "b") val = val "\b"
                else if (e == "f") val = val "\f"
                else if (e == "n") val = val "\n"
                else if (e == "r") val = val "\r"
                else if (e == "t") val = val "\t"
                else { ok = 0; break }
                j += 2; continue
              }
              if (d == "\"") break
              val = val d; j++
            }
            if (!ok) { i = n + 1; break }
            i = j + 1
            if (depth == 1 && val == "app") {
              while (i <= n && ws(substr(s, i, 1))) i++
              if (substr(s, i, 1) != ":") { i = n + 1; break }
              i++
              while (i <= n && ws(substr(s, i, 1))) i++
              if (substr(s, i, 1) != "\"") { i = n + 1; break }
              j = i + 1; app = ""; ok2 = 1
              while (j <= n) {
                d = substr(s, j, 1)
                if (d == "\\") {
                  e = substr(s, j + 1, 1)
                  if (e == "\"" || e == "\\" || e == "/") app = app e
                  else if (e == "b") app = app "\b"
                  else if (e == "f") app = app "\f"
                  else if (e == "n") app = app "\n"
                  else if (e == "r") app = app "\r"
                  else if (e == "t") app = app "\t"
                  else { ok2 = 0; break }
                  j += 2; continue
                }
                if (d == "\"") break
                app = app d; j++
              }
              if (ok2) result = app
              i = n + 1; break
            }
            continue
          }
          if (c == "{" || c == "[") { depth++; i++; continue }
          if (c == "}" || c == "]") { depth--; i++; continue }
          i++
        }
        printf "%s", result
      }' "$state" 2>/dev/null || true
    )"
  fi
  printf '%s' "$out"
}

if [ -z "$APP" ]; then
  STATE="${XDG_CONFIG_HOME:-$HOME/.config}/close/launcher.json"
  if [ -r "$STATE" ]; then
    APP="$(launcher_json_app "$STATE")"
  fi
fi

if [ -z "$APP" ]; then
  for candidate in "/Applications/Close Agent.app" "$HOME/Applications/Close Agent.app"; do
    if [ -x "$candidate/Contents/Resources/close-cli/close" ]; then APP="$candidate"; break; fi
  done
fi

if [ -z "$APP" ] || [ ! -x "$APP/Contents/Resources/close-cli/close" ]; then
  printf 'close: Close Agent.app not found.\n  install to /Applications, or set CLOSE_APP_PATH=<path to .app>\n' >&2
  exit 127
fi

exec "$APP/Contents/Resources/close-cli/close" "$@"
