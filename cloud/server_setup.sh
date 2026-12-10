#!/usr/bin/env bash
# Install or update the desk on an Ubuntu 24.04 server (Oracle Cloud Always Free).
# The upload script (cloud/server.ps1) runs this on the server; you never need to run it by hand.
#
#   sudo bash cloud/server_setup.sh            # from the unpacked code folder
#   sudo DESK_DOMAIN=mydesk.duckdns.org bash cloud/server_setup.sh   # a chosen name (remembered for later updates)
#
# What it sets up (safe to run again: each run only updates the code and restarts):
#   /opt/optionselling/app    the code (replaced on every update)
#   /opt/optionselling/data   the database, sessions and instrument lists (kept across updates)
#   /opt/optionselling/.config/optionselling   the desk login, broker tokens (kept, never in git)
#   optionselling-desk.service  runs the desk all the time, restarts it if it stops, starts at boot
#   Caddy                       the only way in: HTTPS on 443 with a free Let's Encrypt certificate
# The desk itself listens on 127.0.0.1 only, and every page needs the desk login.
set -euo pipefail

[ "$(id -u)" -eq 0 ] || { echo "run with sudo" >&2; exit 1; }
SRC="$(cd "$(dirname "$0")/.." && pwd)"
ROOT=/opt/optionselling
PORT=8765

echo "== Swap (servers with under 3 GB of memory, like Oracle's free 1 GB AMD one)"
if [ "$(awk '/MemTotal/ {print $2}' /proc/meminfo)" -lt 3000000 ] && ! swapon --show | grep -q /swapfile; then
  fallocate -l 2G /swapfile 2>/dev/null || dd if=/dev/zero of=/swapfile bs=1M count=2048 status=none
  chmod 600 /swapfile
  mkswap /swapfile >/dev/null
  swapon /swapfile
  grep -q '^/swapfile ' /etc/fstab || echo '/swapfile none swap sw 0 0' >> /etc/fstab
fi

echo "== Packages"
if ! command -v caddy >/dev/null || [ ! -x "$ROOT/venv/bin/python" ]; then
  timedatectl set-timezone Asia/Kolkata || true
  apt-get update -y
  # Keep the firewall rules across reboots without asking (the Minimal image may not have this).
  echo "iptables-persistent iptables-persistent/autosave_v4 boolean true" | debconf-set-selections
  echo "iptables-persistent iptables-persistent/autosave_v6 boolean true" | debconf-set-selections
  DEBIAN_FRONTEND=noninteractive apt-get install -y python3-venv python3-pip caddy sqlite3 curl \
    iptables iptables-persistent
fi

echo "== Desk user and folders"
id desk >/dev/null 2>&1 || useradd --system --home-dir "$ROOT" --shell /usr/sbin/nologin desk
mkdir -p "$ROOT/data" "$ROOT/.config/optionselling"
chmod 700 "$ROOT/.config" "$ROOT/.config/optionselling"

echo "== Python packages"
[ -x "$ROOT/venv/bin/python" ] || python3 -m venv "$ROOT/venv"
"$ROOT/venv/bin/pip" install --quiet --upgrade pip
"$ROOT/venv/bin/pip" install --quiet "numpy>=1.24" "scipy>=1.10" "requests>=2.31" "websocket-client>=1.8"

echo "== Code"
if [ "$SRC" != "$ROOT/app" ]; then
  rm -rf "$ROOT/app.new"
  mkdir -p "$ROOT/app.new"
  cp -a "$SRC/optionselling" "$SRC/pyproject.toml" "$SRC/cloud" "$ROOT/app.new/"
  rm -rf "$ROOT/app.old"
  [ -d "$ROOT/app" ] && mv "$ROOT/app" "$ROOT/app.old"
  mv "$ROOT/app.new" "$ROOT/app"
fi
chown -R desk:desk "$ROOT"
chown -R root:root "$ROOT/app" "$ROOT/venv"      # the desk can read its code but not change it

echo "== Desk login"
LOGIN="$ROOT/.config/optionselling/desk_login.json"
if [ ! -s "$LOGIN" ]; then
  if [ -t 0 ]; then
    echo "Choose the login you'll use on the laptop and the phone."
    read -rp "Username [desk]: " user
    sudo -u desk -H env PYTHONPATH="$ROOT/app" "$ROOT/venv/bin/python" -m optionselling.cli \
      set-login --username "${user:-desk}" --login-file "$LOGIN"
  else
    echo "No desk login yet: run again from a terminal (ssh -t) to choose one." >&2
    exit 1
  fi
fi

echo "== Service"
cat > /etc/systemd/system/optionselling-desk.service <<UNIT
[Unit]
Description=Option selling desk
After=network-online.target
Wants=network-online.target

[Service]
User=desk
Group=desk
WorkingDirectory=$ROOT
Environment=HOME=$ROOT
Environment=PYTHONPATH=$ROOT/app
Environment=PYTHONUNBUFFERED=1
Environment=TZ=Asia/Kolkata
Environment=OPTIONSELLING_SECURE_COOKIE=1
ExecStart=$ROOT/venv/bin/python -m optionselling.cli ui --host 127.0.0.1 --port $PORT --db $ROOT/data/desk.db --login-file $LOGIN
Restart=always
RestartSec=5
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=$ROOT/data $ROOT/.config

[Install]
WantedBy=multi-user.target
UNIT
# The exit guard: SL and target exits for live SimLab positions in a process of its own, so a desk that is
# restarting, busy or down still has its positions watched (optionselling/exit_guard.py). Paper only.
cat > /etc/systemd/system/optionselling-exits.service <<UNIT
[Unit]
Description=Option selling desk: exit guard
After=network-online.target
Wants=network-online.target

[Service]
User=desk
Group=desk
WorkingDirectory=$ROOT
Environment=HOME=$ROOT
Environment=PYTHONPATH=$ROOT/app
Environment=PYTHONUNBUFFERED=1
Environment=TZ=Asia/Kolkata
ExecStart=$ROOT/venv/bin/python -m optionselling.cli exit-guard --db $ROOT/data/desk.db
Restart=always
RestartSec=5
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=$ROOT/data $ROOT/.config

[Install]
WantedBy=multi-user.target
UNIT
systemctl daemon-reload
systemctl enable --quiet optionselling-desk optionselling-exits
systemctl restart optionselling-desk
systemctl restart optionselling-exits

echo "== HTTPS"
# A chosen name (DESK_DOMAIN, e.g. a DuckDNS one) is remembered, so later updates keep it.
DOMAIN_FILE="$ROOT/desk_domain"
if [ -n "${DESK_DOMAIN:-}" ]; then
  echo "$DESK_DOMAIN" > "$DOMAIN_FILE"
elif [ -s "$DOMAIN_FILE" ]; then
  DESK_DOMAIN="$(cat "$DOMAIN_FILE")"
fi
# The IP's sslip.io name always answers too, so an old bookmark keeps working.
ip="$(curl -fsS --max-time 10 https://api.ipify.org || true)"
SSLIP=""
[ -n "$ip" ] && SSLIP="${ip//./-}.sslip.io"
[ -n "${DESK_DOMAIN:-}" ] || DESK_DOMAIN="$SSLIP"
[ -n "$DESK_DOMAIN" ] || { echo "could not find this server's public IP; set DESK_DOMAIN" >&2; exit 1; }
SITES="$DESK_DOMAIN"
[ -n "$SSLIP" ] && [ "$SSLIP" != "$DESK_DOMAIN" ] && SITES="$DESK_DOMAIN, $SSLIP"
cat > /etc/caddy/Caddyfile <<CADDY
$SITES {
	encode gzip
	header {
		Strict-Transport-Security "max-age=31536000"
		X-Content-Type-Options nosniff
		Referrer-Policy no-referrer
	}
	reverse_proxy 127.0.0.1:$PORT
}
CADDY
systemctl enable --quiet caddy
systemctl reload caddy 2>/dev/null || systemctl restart caddy

echo "== Firewall (ports 80 and 443; Oracle's Ubuntu image blocks them by default)"
for p in 80 443; do
  iptables -C INPUT -p tcp --dport "$p" -m state --state NEW -j ACCEPT 2>/dev/null \
    || iptables -I INPUT 1 -p tcp --dport "$p" -m state --state NEW -j ACCEPT
done
if command -v netfilter-persistent >/dev/null; then netfilter-persistent save >/dev/null 2>&1 || true; fi

sleep 3
if systemctl is-active --quiet optionselling-desk; then
  echo
  echo "Desk is running.  Open on the laptop and the phone:  https://$DESK_DOMAIN"
  echo "(The first visit can take a minute while the certificate is issued.)"
else
  echo "The desk did not start. Last log lines:" >&2
  journalctl -u optionselling-desk -n 30 --no-pager >&2
  exit 1
fi
