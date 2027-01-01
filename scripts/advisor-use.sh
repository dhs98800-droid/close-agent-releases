#!/bin/bash
# Switch the Close Agent advisor model (v1.1.22)
# Run it directly, or: bash switch-advisor.command
CFG="$HOME/.close-code/config.toml"
if [ -n "$CLOSE_CONFIG" ]; then CFG="$CLOSE_CONFIG"; fi

if [ ! -f "$CFG" ]; then
  echo "Config not found: $CFG"
  read -n 1 -s -r -p "Press any key to exit"; echo; exit 1
fi

NAMES=$(mktemp)
trap 'rm -f "$NAMES"' EXIT
awk '
  /^\[\[profiles\]\]/ { inp=1; next }
  /^\[/ { inp=0 }
  inp && /^[[:space:]]*name[[:space:]]*=/ {
    line=$0; sub(/^[^\"]*\"/,"",line); sub(/\".*/,"",line); print line
  }' "$CFG" > "$NAMES"

COUNT=$(wc -l < "$NAMES" | tr -d ' ')
if [ "$COUNT" -eq 0 ]; then
  echo "The config has no [[profiles]]; add a model in the app first."
  read -n 1 -s -r -p "Press any key to exit"; echo; exit 1
fi

CUR=$(awk '
  /^\[advisor\]/ { inp=1; next }
  /^\[/ { inp=0 }
  inp && /^[[:space:]]*profile[[:space:]]*=/ {
    line=$0; sub(/^[^\"]*\"/,"",line); sub(/\".*/,"",line); print line; exit
  }' "$CFG")

echo "Current advisor: $CUR"
echo
nl -ba "$NAMES"
echo "  q) quit"
echo
read -r -p "Pick an advisor model (enter a number): " pick
case "$pick" in
  q|Q) exit 0 ;;
esac
if ! [[ "$pick" =~ ^[0-9]+$ ]] || [ "$pick" -lt 1 ] || [ "$pick" -gt "$COUNT" ]; then
  echo "Invalid number."; read -n 1 -s -r -p "Press any key to exit"; echo; exit 1
fi
NEW=$(sed -n "${pick}"p "$NAMES")

cp "$CFG" "$CFG.bak-advisor"
if ! python3 - "$CFG" "$NEW" <<'PY'
import io, re, sys
path, new = sys.argv[1], sys.argv[2]
lines = io.open(path, encoding="utf-8").read().splitlines()
out, in_adv, replaced = [], False, False
for line in lines:
    st = line.strip()
    if st == "[advisor]":
        in_adv = True
        out.append(line)
        continue
    if in_adv and st.startswith("[") and st != "[advisor]":
        if not replaced:
            out.append('profile = "%s"' % new)
            replaced = True
        in_adv = False
    if in_adv and re.match(r"^\s*profile\s*=", line):
        out.append('profile = "%s"' % new)
        replaced = True
        continue
    out.append(line)
if not replaced:
    out += ["", "[advisor]", "enabled = true", 'profile = "%s"' % new, 'mode = "auto"']
io.open(path, "w", encoding="utf-8").write("\n".join(out) + "\n")
PY
then
  echo "" >&2
  echo "Could not write the config: $CFG was not changed; the advisor is still: $CUR" >&2
  echo "(backup: $CFG.bak-advisor)" >&2
  read -n 1 -s -r -p "Press any key to exit" >&2; echo >&2
  exit 1
fi

# Read the value back: the python above can exit 0 while writing something the
# app cannot use (a different section, a broken line), and reporting
# "switched" for a config that did not change is worse than reporting nothing (SCR-006).
NOW=$(awk '
  /^\[advisor\]/ { inp=1; next }
  /^\[/ { inp=0 }
  inp && /^[[:space:]]*profile[[:space:]]*=/ {
    line=$0; sub(/^[^\"]*\"/,"",line); sub(/\".*/,"",line); print line; exit
  }' "$CFG")
if [ "$NOW" != "$NEW" ]; then
  echo "" >&2
  echo "Could not write the config: read back \"$NOW\" instead of \"$NEW\"; backup restored." >&2
  cp "$CFG.bak-advisor" "$CFG"
  read -n 1 -s -r -p "Press any key to exit" >&2; echo >&2
  exit 1
fi

echo
echo "Advisor switched to: $NEW"
echo "Takes effect on the next turn (no app restart needed). Backup: $CFG.bak-advisor"
echo "To turn it off for now: set enabled to false under [advisor]."
read -n 1 -s -r -p "Press any key to close"; echo
