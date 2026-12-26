#!/usr/bin/env bash
# Server 1 (root, service optiondesk-engines-sync): every 10 s sends server 2 the settings the desks share (today's
# broker token, Telegram settings, day rules, the market calendar) and a sign of life, and brings back the engines' risk snapshots, so the Nifty desk's
# risk view adds up every index. Over the private network, with a key server 2 lets run engines-sync-recv only.
set -uo pipefail
. /usr/local/sbin/engines-common.sh
SHARED="$S1_ROOT/data/shared"
CFG="$S1_ROOT/.config/optionselling"
SSH=(ssh -i "$SYNC_SSH_KEY" -o BatchMode=yes -o ConnectTimeout=5 -o ServerAliveInterval=5 -o UserKnownHostsFile=/root/.ssh/engines_known_hosts -o StrictHostKeyChecking=yes "ubuntu@$S2_PRIVATE")
fails=0
while true; do
  tmp="$(mktemp -d)"
  [ -f "$CFG/brokers/desk.broker.json" ] && cp -p "$CFG/brokers/desk.broker.json" "$tmp/"
  [ -f "$CFG/telegram.json" ] && cp -p "$CFG/telegram.json" "$tmp/"
  [ -f "$SHARED/day_rules.json" ] && cp -p "$SHARED/day_rules.json" "$tmp/"
  [ -f "$SHARED/market_calendar.json" ] && cp -p "$SHARED/market_calendar.json" "$tmp/"
  # a sign of life: the Bank Nifty engine on server 2 says on Telegram when it stops coming, or when the desk is down
  if curl -s -o /dev/null -m 4 "http://127.0.0.1:${DESK_PORT:-8765}/login"; then desk=up; else desk=down; fi
  printf '{"desk": "%s", "at": %s}\n' "$desk" "$(date +%s)" >"$tmp/server1.json"
  mkdir "$tmp/in"
  if tar cf - -C "$tmp" --exclude=in . | timeout 30 "${SSH[@]}" sync >"$tmp/risk.tar" 2>"$tmp/err" && tar xf "$tmp/risk.tar" -C "$tmp/in" --no-same-owner 2>/dev/null; then
    for e in $ENGINES; do
      IFS=: read -r _ _ r <<<"$e"
      f="$tmp/in/risk_$r.json"
      [ -f "$f" ] && [ ! -L "$f" ] && install -o desk -g desk -m 644 "$f" "$SHARED/.risk_$r.json.sync" && mv -f "$SHARED/.risk_$r.json.sync" "$SHARED/risk_$r.json"
    done
    [ "$fails" -gt 0 ] && echo "engines sync: working again after $fails failed rounds"
    fails=0
  else
    fails=$((fails + 1))
    [ "$fails" = 1 ] || [ $((fails % 30)) = 0 ] && echo "engines sync: round failed ($fails in a row): $(head -c 300 "$tmp/err")"
  fi
  rm -rf "$tmp"
  sleep 10
done
