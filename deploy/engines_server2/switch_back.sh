#!/usr/bin/env bash
# Server 1 (run as root): engines back on this server, as before the split. Stops the engines on server 2, brings
# their data back (databases, sessions, footprint folders; what was here is kept in a backup folder), stops the
# sync, takes the "engines on server 2" setting off the desk, restarts the desk (which starts the engines here
# again) and the Bank Nifty exit guard here. The Nifty desk's own flags (its live-order switch) are not touched.
set -euo pipefail
. /usr/local/sbin/engines-common.sh
STAMP="$(date +%Y%m%d-%H%M%S)"
DATA="$S1_ROOT/data"
SSH=(ssh -i "$SYNC_SSH_KEY" -o BatchMode=yes -o ConnectTimeout=10 -o UserKnownHostsFile=/root/.ssh/engines_known_hosts -o StrictHostKeyChecking=yes "ubuntu@$S2_PRIVATE")
say() { printf -- '-- %s\n' "$*"; }
systemctl stop optiondesk-engines-sync 2>/dev/null || true
tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
if [ "${1:-}" = "--keep-local-data" ]; then
  say "server 2's data NOT brought back (--keep-local-data): the engines carry on from this server's older copy"
  "${SSH[@]}" export >/dev/null || say "WARNING: could not stop the engines on server 2"
else
  "${SSH[@]}" export >"$tmp/engines.tar"
  tar tf "$tmp/engines.tar" >/dev/null
  systemctl stop optionselling-desk
  mkdir -p "$DATA/before-switch-back-$STAMP"
  for e in $ENGINES; do
    IFS=: read -r k _ _ <<<"$e"
    for f in "desk_$k.db" "desk_$k.db-wal" "desk_$k.db-shm" "desk_$k.session.pickle" "footprint_$k"; do
      [ -e "$DATA/$f" ] && mv "$DATA/$f" "$DATA/before-switch-back-$STAMP/"
    done
  done
  tar xf "$tmp/engines.tar" -C "$DATA" --no-same-owner
  chown -R desk:desk "$DATA"
  say "engine data back from server 2 (this server's old copy in $DATA/before-switch-back-$STAMP)"
fi
rm -f "$DROPIN"
systemctl daemon-reload
systemctl restart optionselling-desk
systemctl enable --quiet optionselling-exits-banknifty
systemctl restart optionselling-exits-banknifty
systemctl disable --quiet optiondesk-engines-sync 2>/dev/null || true
say "desk restarted with its engines here; Bank Nifty exit guard on here; sync off"
for _ in $(seq 1 30); do pgrep -f -- "--underlying banknifty .*ui .*$DATA/desk_banknifty.db" >/dev/null && break; sleep 2; done
pgrep -af -- "--underlying [a-z0-9]* .*ui .*$DATA/desk_" | sed 's/--no-login.*/--no-login/' || true
say "SWITCHED BACK"
