#!/usr/bin/env bash
# Server 2: the only command server 1's sync key may run (authorized_keys forced command, which passes the
# command the key asked for as the one argument). Modes:
#   sync     stdin: a tar of the settings server 1 shares (broker token, Telegram, day rules, market calendar, its sign of life); each whitelisted
#            file is installed only when its content changed. stdout: a tar of the engines' risk snapshots.
#   export   for switching back: stops the engines and the Bank Nifty exit guard, then writes a tar of their
#            data (databases, sessions, footprint folders) to stdout.
#   status   one line per engine service: name and state.
#   backup-* the daily backup and the import (deploy/backup/): what server 1 asks of this server.
set -euo pipefail
. /usr/local/sbin/engines-common.sh
mode="${1:-}"
case "$mode" in
  backup-*) exec /usr/local/lib/optiondesk-backup/optiondesk-backup backup "$mode" ;;
  sync)
    tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
    head -c 2000000 | tar xf - -C "$tmp" --no-same-owner --no-overwrite-dir 2>/dev/null || true
    put() {  # whitelisted source name in the tar, destination
      local src="$tmp/$1" dst="$2"
      [ -f "$src" ] && [ ! -L "$src" ] || return 0
      cmp -s "$src" "$dst" 2>/dev/null && return 0
      install -o desk -g desk -m 600 "$src" "$dst.sync-tmp" && mv -f "$dst.sync-tmp" "$dst"
    }
    put desk.broker.json "$S2_ROOT/.config/optionselling/brokers/desk.broker.json"
    put telegram.json "$S2_ROOT/.config/optionselling/telegram.json"
    put day_rules.json "$S2_ROOT/data/shared/day_rules.json"
    put market_calendar.json "$S2_ROOT/data/shared/market_calendar.json"
    put server1.json "$S2_ROOT/data/shared/server1.json"
    for e in $ENGINES; do IFS=: read -r _ _ r <<<"$e"; [ -f "$S2_ROOT/data/shared/risk_$r.json" ] && echo "risk_$r.json"; done |
      tar cf - -C "$S2_ROOT/data/shared" -T -
    ;;
  export)
    for e in $ENGINES; do IFS=: read -r k _ _ <<<"$e"; systemctl stop "optiondesk-engine-$k"; done
    systemctl stop optiondesk-exits-banknifty
    cd "$S2_ROOT/data"
    files=()
    for e in $ENGINES; do
      IFS=: read -r k _ _ <<<"$e"
      for f in "desk_$k.db" "desk_$k.db-wal" "desk_$k.db-shm" "desk_$k.session.pickle" "footprint_$k"; do [ -e "$f" ] && files+=("$f"); done
    done
    tar cf - "${files[@]}"
    ;;
  status)
    for e in $ENGINES; do IFS=: read -r k _ _ <<<"$e"; echo "optiondesk-engine-$k $(systemctl is-active "optiondesk-engine-$k" || true)"; done
    echo "optiondesk-exits-banknifty $(systemctl is-active optiondesk-exits-banknifty || true)"
    ;;
  *) echo "engines-sync-recv: unknown mode" >&2; exit 2 ;;
esac
