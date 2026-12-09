#!/usr/bin/env bash
# Tailscale without sudo: runs as you, from your home folder, in "userspace" mode.
#
#   ./tailscale_nosudo.sh
#
# - Downloads Tailscale's official static build into ~/.local/tailscale (checksum verified).
# - Starts it without root (--tun=userspace-networking). In this mode other devices on your
#   Tailscale network reach this laptop's local services: the desk listens on 127.0.0.1 and your
#   phone opens http://<this laptop's Tailscale IP>:8765.
# - The first run prints a login link: open it, sign in (free account), and approve the laptop.
# Safe to re-run; start_desk.sh runs it for you after a reboot.
set -euo pipefail

DIR="$HOME/.local/tailscale"
SOCK="$DIR/tailscaled.sock"
TS=("$DIR/tailscale" "--socket=$SOCK")
mkdir -p "$DIR/state"
chmod 700 "$DIR"

case "$(uname -m)" in
  x86_64) ARCH=amd64 ;;
  aarch64|arm64) ARCH=arm64 ;;
  *) echo "Unsupported CPU: $(uname -m)" >&2; exit 1 ;;
esac

if [ ! -x "$DIR/tailscaled" ]; then
  echo "Downloading Tailscale (official static build)…"
  NAME="$(curl -fsSL "https://pkgs.tailscale.com/stable/?mode=json" \
    | python3 -c "import json, sys; print(json.load(sys.stdin)['Tarballs']['$ARCH'])")"
  curl -fsSL "https://pkgs.tailscale.com/stable/$NAME" -o "$DIR/download.tgz"
  WANT="$(curl -fsSL "https://pkgs.tailscale.com/stable/$NAME.sha256" | tr -d '[:space:]')"
  GOT="$(sha256sum "$DIR/download.tgz" | cut -d' ' -f1)"
  if [ "$WANT" != "$GOT" ]; then
    rm -f "$DIR/download.tgz"
    echo "Checksum does not match; not installing. Try again later." >&2
    exit 1
  fi
  tar -xzf "$DIR/download.tgz" -C "$DIR" --strip-components=1 --wildcards '*/tailscale' '*/tailscaled'
  rm -f "$DIR/download.tgz"
  echo "Installed $NAME into $DIR"
fi

if ! pgrep -u "$(id -u)" -f "$DIR/tailscaled" >/dev/null 2>&1; then
  echo "Starting Tailscale (no root, userspace mode)…"
  nohup "$DIR/tailscaled" --tun=userspace-networking --statedir="$DIR/state" --socket="$SOCK" \
    >"$DIR/tailscaled.log" 2>&1 &
  for _ in $(seq 1 50); do [ -S "$SOCK" ] && break; sleep 0.2; done
  [ -S "$SOCK" ] || { echo "Tailscale did not start; see $DIR/tailscaled.log" >&2; exit 1; }
fi

# First time: prints a link to sign in and approve this laptop. Later: does nothing.
"${TS[@]}" up --hostname=option-desk-laptop

IP="$("${TS[@]}" ip -4 | head -n1)"
echo
echo "Tailscale is on. This laptop's Tailscale address: $IP"
echo "On the iPhone: install the Tailscale app (App Store, free), sign in with the same account,"
echo "then start the desk with ./start_desk.sh and open http://$IP:8765"
