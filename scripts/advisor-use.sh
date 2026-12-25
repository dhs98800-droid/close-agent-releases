#!/bin/bash
# 切换 Close Agent 的顾问模型（v1.1.22）
# 双击运行，或：bash 切换顾问.command
CFG="$HOME/.close-code/config.toml"
if [ -n "$CLOSE_CONFIG" ]; then CFG="$CLOSE_CONFIG"; fi

if [ ! -f "$CFG" ]; then
  echo "找不到配置：$CFG"
  read -n 1 -s -r -p "按任意键退出"; echo; exit 1
fi

NAMES=$(mktemp)
trap 'rm -f "$NAMES"' EXIT
awk '
  /^\[\[profiles\]\]/ { inp=1; next }
  /^\[/ { inp=0 }
  inp && /^[[:space:]]*name[[:space:]]*=/ {
    line=$0; sub(/^[^"]*"/,"",line); sub(/".*/,"",line); print line
  }' "$CFG" > "$NAMES"

COUNT=$(wc -l < "$NAMES" | tr -d ' ')
if [ "$COUNT" -eq 0 ]; then
  echo "配置里没有 [[profiles]]，先在应用里添加一个模型。"
  read -n 1 -s -r -p "按任意键退出"; echo; exit 1
fi

CUR=$(awk '
  /^\[advisor\]/ { inp=1; next }
  /^\[/ { inp=0 }
  inp && /^[[:space:]]*profile[[:space:]]*=/ {
    line=$0; sub(/^[^"]*"/,"",line); sub(/".*/,"",line); print line; exit
  }' "$CFG")

echo "当前顾问：$CUR"
echo
nl -ba "$NAMES"
echo "  q) 退出"
echo
read -r -p "选一个顾问模型（输入序号）： " pick
case "$pick" in
  q|Q) exit 0 ;;
esac
if ! [[ "$pick" =~ ^[0-9]+$ ]] || [ "$pick" -lt 1 ] || [ "$pick" -gt "$COUNT" ]; then
  echo "无效序号。"; read -n 1 -s -r -p "按任意键退出"; echo; exit 1
fi
NEW=$(sed -n "$pick"p "$NAMES")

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
  echo "写配置失败：$CFG 没有被改动，顾问仍是：$CUR" >&2
  echo "（备份：$CFG.bak-advisor）" >&2
  read -n 1 -s -r -p "按任意键退出" >&2; echo >&2
  exit 1
fi

# Read the value back: the python above can exit 0 while writing something the
# app cannot use (a different section, a broken line), and reporting
# "已切换" for a config that did not change is worse than reporting nothing (SCR-006).
NOW=$(awk '
  /^\[advisor\]/ { inp=1; next }
  /^\[/ { inp=0 }
  inp && /^[[:space:]]*profile[[:space:]]*=/ {
    line=$0; sub(/^[^"]*"/,"",line); sub(/".*/,"",line); print line; exit
  }' "$CFG")
if [ "$NOW" != "$NEW" ]; then
  echo "" >&2
  echo "写配置失败：回读到的是 \"$NOW\"，不是 \"$NEW\"；已还原备份。" >&2
  cp "$CFG.bak-advisor" "$CFG"
  read -n 1 -s -r -p "按任意键退出" >&2; echo >&2
  exit 1
fi

echo
echo "顾问已切换为：$NEW"
echo "下一回合生效（应用不用重启）。备份：$CFG.bak-advisor"
echo "想临时关掉：把 [advisor] 里的 enabled 改成 false。"
read -n 1 -s -r -p "按任意键关闭"; echo
