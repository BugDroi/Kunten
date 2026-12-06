#!/usr/bin/env bash
# Verify cookies are readable + authenticated, JS runtime present,
# premium detection, and which audio format is actually picked.
set -uo pipefail

PY="${YUME_PYTHON:-/home/ikuma/Music/ytm-tui/.venv/bin/python}"
URL="${1:-https://music.youtube.com/watch?v=9RfVp-GhKfs}"
CONFIG="${HOME}/.config/yume/config.json"
CK_FILE="${COOKIES_FILE:-/home/ikuma/Downloads/cookies (1).txt}"
DENO="$(command -v deno 2>/dev/null || echo "${HOME}/.local/bin/deno")"

# Resolve cookies args from Kunten config if not overridden.
MODE=$(python3 -c "import json;print(json.load(open('$CONFIG')).get('cookies_mode','none'))" 2>/dev/null || echo none)
if [ "${USE_CONFIG:-1}" = "1" ] && [ -f "$CONFIG" ]; then
  CK_FILE=$(python3 -c "import json;print(json.load(open('$CONFIG')).get('cookies_file','$CK_FILE'))" 2>/dev/null || echo "$CK_FILE")
fi
COOKIES_ARGS=()
if [ -n "${COOKIES_FILE:-}" ] || { [ "$MODE" = "file" ] && [ -f "$CK_FILE" ]; }; then
  COOKIES_ARGS=(--cookies "$CK_FILE")
  echo "cookies: FILE  $CK_FILE"
elif [ "$MODE" = "browser" ]; then
  BROWSER=$(python3 -c "import json;print(json.load(open('$CONFIG')).get('cookies_browser','chromium'))" 2>/dev/null || echo chromium)
  COOKIES_ARGS=(--cookies-from-browser "$BROWSER")
  echo "cookies: BROWSER $BROWSER"
else
  echo "cookies: NONE"
fi

JS_ARGS=()
if [ -x "$DENO" ]; then JS_ARGS=(--js-runtimes "deno:$DENO" --remote-components ejs:github); echo "JS runtime: deno $DENO"; else echo "JS runtime: NOT FOUND (need deno) -> premium likely unavailable"; fi

echo; echo "================ (1) cookies auth + Premium + chosen format ================"
"$PY" -m yt_dlp -v --no-warnings --no-playlist --skip-download -f bestaudio/best \
  "${COOKIES_ARGS[@]}" "${JS_ARGS[@]}" \
  --print '%(format_id)s|%(acodec)s|%(abr)s|%(ext)s' "$URL" 2>&1 \
  | grep -iE 'Premium subscription|keyring|cannot decrypt|Extracted|logged|^[0-9]+\|' | tail -8

echo; echo "================ (2) cookies.txt YouTube auth names ================"
python3 - "$CK_FILE" <<'PY' 2>/dev/null || echo "(not a file cookies source)"
import sys
AUTH=['SAPISID','__Secure-1PAPISID','__Secure-3PAPISID','SID','__Secure-1PSID','__Secure-3PSID','LOGIN_INFO','HSID','SSID','APISID','SIDCC','__Secure-1PSIDCC','__Secure-3PSIDCC','__Secure-1PSIDTS','__Secure-3PSIDTS']
rows=[l.split('\t') for l in open(sys.argv[1],encoding='utf-8',errors='replace') if l.strip() and not l.startswith('#')]
names=set(r[5] for r in rows if len(r)>=7 and 'youtube.com' in r[0])
print("youtube rows:",sum(1 for r in rows if len(r)>=7 and 'youtube.com' in r[0]))
for k in AUTH: print(f"  {k:20}",'YES' if k in names else '-')
PY

echo; echo "================ (3) available audio formats ================"
"$PY" -m yt_dlp --no-warnings --no-playlist --skip-download --list-formats \
  "${COOKIES_ARGS[@]}" "${JS_ARGS[@]}" "$URL" 2>/dev/null | grep -i 'audio only' | tail -10

echo; echo "premium high-quality = opus 263k (774) or AAC ~256k (141); plain best = opus 135k (251)"
