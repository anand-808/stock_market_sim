#!/usr/bin/env bash
# Run the preview desk on this Windows laptop, in Git Bash, simulator only, no login (it listens on 127.0.0.1 only):
#
#   bash deploy/run_preview_windows.sh          # start:  http://localhost:8771, one desk with Nifty, Bank Nifty
#                                               #         and the new indices in its index selector
#   bash deploy/run_preview_windows.sh stop     # stop it
#
# Its files are in ~/optiondesk_preview (binary, databases, logs); the server, the live desk and your other
# folders are not touched. No broker token is copied, so it shows simulated prices until you enter one in Settings.
# The Windows build is for this preview only: the server runs the Linux binaries in deploy/bin.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
ROOT="$HOME/optiondesk_preview"
PORT="${PREVIEW_PORT:-8771}"
INDICES="${PREVIEW_INDICES:-sensex,finnifty,midcpnifty,niftynxt50}"
EXE="$ROOT/bin/optionselling-rs.exe"
win() { if command -v cygpath >/dev/null; then cygpath -w "$1"; else echo "$1"; fi; }

if [ "${1:-}" = stop ]; then
  for f in "$ROOT"/run/*.pid; do
    [ -f "$f" ] || continue
    taskkill //PID "$(cat "$f")" //T //F >/dev/null 2>&1 || true
    rm -f "$f"
  done
  echo "preview stopped"
  exit 0
fi

mkdir -p "$ROOT/bin" "$ROOT/data" "$ROOT/run" "$ROOT/home"
GZ="$HERE/bin/optionselling-rs-windows-x86_64.exe.gz"
want="$(cut -d' ' -f1 "$GZ.sha256")"; got="$(sha256sum "$GZ" | cut -d' ' -f1)"
[ "$want" = "$got" ] || { echo "checksum mismatch on $GZ" >&2; exit 1; }
"$0" stop >/dev/null 2>&1 || true   # also stops the separate Bank Nifty desk an older version of this script started
gunzip -c "$GZ" >"$EXE"

export OPTIONSELLING_TRAINED_DIR; OPTIONSELLING_TRAINED_DIR="$(win "$REPO/python/optionselling/trained")"
export OPTIONSELLING_SECRETS_DIR; OPTIONSELLING_SECRETS_DIR="$(win "$ROOT/home/.config/optionselling")"
export OPTIONSELLING_TELEGRAM_FILE; OPTIONSELLING_TELEGRAM_FILE="$(win "$ROOT/home/no-telegram.json")"
export OPTIONSELLING_DESK_LOGIN; OPTIONSELLING_DESK_LOGIN="$(win "$ROOT/home/no-login.json")"
unset OPTIONSELLING_TELEGRAM_TOKEN OPTIONSELLING_TELEGRAM_CHAT_ID OPTIONSELLING_UNDERLYING OPTIONSELLING_BROKER_STEM || true

cd "$ROOT"
nohup "$EXE" ui --host 127.0.0.1 --port "$PORT" --db "$(win "$ROOT/data/preview.db")" --no-login --no-telegram \
  --indices "$INDICES" >"$ROOT/run/nifty.log" 2>&1 &
PID=$!; sleep 1
# Git Bash has process numbers of its own; taskkill needs the Windows one
cat "/proc/$PID/winpid" 2>/dev/null >"$ROOT/run/nifty.pid" || echo "$PID" >"$ROOT/run/nifty.pid"

ok=1
for pair in "One desk (Nifty, Bank Nifty and the new indices):$PORT:nifty"; do
  IFS=: read -r name port log <<<"$pair"
  code=000
  for _ in $(seq 1 45); do
    code="$(curl -s -o /dev/null -w '%{http_code}' --max-time 3 "http://127.0.0.1:$port/" || true)"
    case "$code" in 200|302|303) break ;; esac
    sleep 2
  done
  case "$code" in
    200|302|303) echo "$name: http://localhost:$port" ;;
    *) ok=0; echo "$name did not start (HTTP $code); last lines of $ROOT/run/$log.log:"; tail -20 "$ROOT/run/$log.log" ;;
  esac
done
[ "$ok" = 1 ] && echo "PREVIEW RUNNING (stop it with: bash deploy/run_preview_windows.sh stop)" || exit 1
