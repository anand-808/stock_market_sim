#!/usr/bin/env bash
# Start the desk so your iPhone can reach it privately through Tailscale.
#
#   ./start_desk.sh
#
# - First run asks you to choose a username and password for the desk's login page. Only a salted
#   hash is kept, in ~/.config/optionselling/desk_login.json (outside the project).
# - Listens ONLY on your Tailscale address, so nothing on your Wi-Fi/LAN or the internet can reach it.
# - On the phone: open http://<tailscale-ip>:8766 and log in (another port: DESK_PORT=8790 ./start_desk.sh).
# - Keeps running with no page open: tick "Auto step" once and the server steps on its own; the
#   page shows "While you were away" when you come back. Its state is saved in data/.
set -euo pipefail
cd "$(dirname "$0")"

if command -v tailscale >/dev/null 2>&1 && tailscale ip -4 >/dev/null 2>&1; then
  # System Tailscale (installed with sudo): listen on the Tailscale address only.
  HOST="$(tailscale ip -4 | head -n1)"
  PHONE_IP="$HOST"
elif [ -x "$HOME/.local/tailscale/tailscaled" ]; then
  # Tailscale without sudo (./tailscale_nosudo.sh): it hands connections from your Tailscale
  # devices to this laptop's 127.0.0.1, so the desk listens there and nothing else can reach it.
  ./tailscale_nosudo.sh >/dev/null
  HOST=127.0.0.1
  PHONE_IP="$("$HOME/.local/tailscale/tailscale" --socket="$HOME/.local/tailscale/tailscaled.sock" ip -4 | head -n1)"
else
  echo "Tailscale is not set up. Without sudo, run:  ./tailscale_nosudo.sh" >&2
  echo "(With sudo: install from https://tailscale.com/download, then: sudo tailscale up)" >&2
  exit 1
fi

LOGIN_FILE="${OPTIONSELLING_DESK_LOGIN:-$HOME/.config/optionselling/desk_login.json}"
if [ ! -s "$LOGIN_FILE" ] && [ -z "${OPTIONSELLING_DESK_PASSWORD_HASH:-}" ]; then
  echo "First run: choose the login you'll use on your phone."
  read -rp "Username [desk]: " user
  .venv/bin/python -m optionselling.cli set-login --username "${user:-desk}"
fi

PORT="${DESK_PORT:-8766}"  # 8765 is used by the lot sorting desk on this laptop
if (ss -ltn 2>/dev/null || netstat -ltn 2>/dev/null) | grep -qE "[:.]$PORT\b"; then
  echo "Port $PORT is already in use by another program. Pick another: DESK_PORT=8790 ./start_desk.sh" >&2
  exit 1
fi

mkdir -p data
echo "Desk is starting. On your iPhone (Tailscale on) open:  http://$PHONE_IP:$PORT"
# systemd-inhibit keeps the laptop awake while the desk runs, also with the lid closed
# (Ctrl-C ends the desk and lets it sleep normally again). Keep it on the charger.
if command -v systemd-inhibit >/dev/null 2>&1; then
  echo "The laptop stays awake while the desk runs, also with the lid closed. Keep it on the charger."
  exec systemd-inhibit --what=idle:sleep:handle-lid-switch --who=optionselling --why="desk server running" \
    .venv/bin/python -m optionselling.cli ui --host "$HOST" --port "$PORT" --db data/desk.db --fill-days 3
fi
exec .venv/bin/python -m optionselling.cli ui --host "$HOST" --port "$PORT" --db data/desk.db --fill-days 3
