#!/usr/bin/env bash
# Run from the laptop: move the index engines (Bank Nifty, Fin Nifty, Midcap Select, Next 50, Sensex) from server 1
# to server 2. Server 2 must be set up first (setup_server2.sh: binary, models, units, firewall, sync key).
#
#   S1=ubuntu@<server 1> S2=ubuntu@<server 2> SSH_OPTS="-i ~/.ssh/key" BIN=<new binary> EXPECT_S1_SHA=<sha256 now live> \
#     bash deploy/engines_server2/switch_to_server2.sh
#
# Server 1 keeps the web desk, login, the Nifty desk (its flags, live-order switch included, are not touched),
# Telegram, the Nifty exit guard and Bharat's desk. Undo: sudo /usr/local/sbin/engines-switch-back on server 1.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/common.sh"
: "${S1:?S1=ubuntu@server1}" "${S2:?S2=ubuntu@server2}" "${BIN:?BIN=path to the new binary}" "${EXPECT_S1_SHA:?}"
# shellcheck disable=SC2086
SSH1=(ssh -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-} "$S1")
# shellcheck disable=SC2086
SSH2=(ssh -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-} "$S2")
# shellcheck disable=SC2086
SCP=(scp -q -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-})
STAMP="$(date +%Y%m%d-%H%M%S)"
say() { printf '\n== %s %s\n' "$(date +%H:%M:%S)" "$*"; }
die() { printf '\nSTOPPED: %s\n' "$*" >&2; exit 1; }
KEYS="desk_banknifty desk_finnifty desk_midcpnifty desk_niftynxt50 desk_sensex"

say "preflight"
live="$("${SSH1[@]}" "sha256sum $S1_ROOT/optionselling-rs | cut -d' ' -f1")"
[ "$live" = "$EXPECT_S1_SHA" ] || die "server 1 runs $live, not the expected $EXPECT_S1_SHA (another deploy?)"
new="$(sha256sum "$BIN" | cut -d' ' -f1)"
[ "$("${SSH2[@]}" "sha256sum $S2_ROOT/optionselling-rs | cut -d' ' -f1")" = "$new" ] || die "server 2 has another binary than $BIN"
st="$("${SSH1[@]}" "sudo ssh -i $SYNC_SSH_KEY -o BatchMode=yes -o ConnectTimeout=5 -o UserKnownHostsFile=/root/.ssh/engines_known_hosts -o StrictHostKeyChecking=yes ubuntu@$S2_PRIVATE status")" || true
grep -q "optiondesk-engine-banknifty inactive" <<<"$st" || die "server 2 engines are not set up and stopped, or the sync key does not work"
"${SSH1[@]}" "sudo test -s $S1_KEY_FILE" || die "no engines secret on server 1"
exec_line="$("${SSH1[@]}" "systemctl show optionselling-desk -p ExecStart --value")"
grep -q -- '--allow-live-orders' <<<"$exec_line" && LIVE=on || LIVE=off
echo "server 1 live binary $live; new binary $new; Nifty live orders: $LIVE (left as it is)"

say "server 1: new binary (old one kept), sync and switch-back tools"
"${SCP[@]}" "$BIN" "$S1:/tmp/optionselling-rs.s2"
"${SCP[@]}" "$HERE/common.sh" "$HERE/engines_sync.sh" "$HERE/switch_back.sh" "$S1:/tmp/"
"${SSH1[@]}" "set -e
sudo install -m 755 -o root -g root /tmp/common.sh /usr/local/sbin/engines-common.sh
sudo install -m 755 -o root -g root /tmp/engines_sync.sh /usr/local/sbin/engines-sync
sudo install -m 755 -o root -g root /tmp/switch_back.sh /usr/local/sbin/engines-switch-back
printf '[Unit]\nDescription=Option Desk engines on server 2: settings out, risk snapshots back\nAfter=network-online.target\n[Service]\nExecStart=/usr/local/sbin/engines-sync\nRestart=always\nRestartSec=10\n[Install]\nWantedBy=multi-user.target\n' | sudo tee /etc/systemd/system/optiondesk-engines-sync.service >/dev/null
[ \"\$(sha256sum /tmp/optionselling-rs.s2 | cut -d' ' -f1)\" = $new ]
chmod 755 /tmp/optionselling-rs.s2; /tmp/optionselling-rs.s2 --underlying banknifty --help >/dev/null
sudo cp -p $S1_ROOT/optionselling-rs $S1_ROOT/optionselling-rs.bak-$STAMP
sudo install -m 755 -o root -g root /tmp/optionselling-rs.s2 $S1_ROOT/optionselling-rs.new
sudo mv -f $S1_ROOT/optionselling-rs.new $S1_ROOT/optionselling-rs
sudo systemctl daemon-reload"
echo "old binary: $S1_ROOT/optionselling-rs.bak-$STAMP"

say "server 1: desk and Bank Nifty exit guard stop (the engines save their sessions)"
"${SSH1[@]}" "set -e; sudo systemctl stop optionselling-desk optionselling-exits-banknifty; sudo systemctl disable --quiet optionselling-exits-banknifty
for i in \$(seq 1 30); do pgrep -f -- '--underlying [a-z0-9]* .*$S1_ROOT/data/desk_' >/dev/null || break; sleep 1; done
pgrep -af -- '--underlying [a-z0-9]* .*$S1_ROOT/data/desk_' && exit 1 || echo 'no engine left on server 1'"

say "copy the engines' data to server 2"
"${SSH1[@]}" "set -e; cd $S1_ROOT/data; f=(); for k in $KEYS; do for x in \$k.db \$k.db-wal \$k.db-shm \$k.session.pickle footprint_\${k#desk_}; do [ -e \$x ] && f+=(\$x); done; done
sudo mkdir -p backup-engines-$STAMP; sudo cp -a \"\${f[@]}\" backup-engines-$STAMP/; sudo chown -R desk:desk backup-engines-$STAMP
sudo tar cf - \"\${f[@]}\" instruments/indstocks_*_\$(ls instruments | sed -n 's/^indstocks_index_\(.*\)\.csv$/\1/p' | sort | tail -1).csv
cd $S1_ROOT/.config/optionselling; sudo tar cf - brokers/desk.broker.json telegram.json" >"${TMPD:-/tmp}/engines-$STAMP.tar"
# two tars back to back: data, then settings
"${SCP[@]}" "${TMPD:-/tmp}/engines-$STAMP.tar" "$S2:/tmp/engines-data.tar"
rm -f "${TMPD:-/tmp}/engines-$STAMP.tar"
"${SSH2[@]}" "set -e; cd $S2_ROOT/data; sudo tar xf /tmp/engines-data.tar --no-same-owner
sudo tar xf /tmp/engines-data.tar -C $S2_ROOT/.config/optionselling --no-same-owner --ignore-zeros brokers/desk.broker.json telegram.json
sudo chown -R desk:desk $S2_ROOT/data $S2_ROOT/.config; sudo chmod 600 $S2_ROOT/.config/optionselling/brokers/desk.broker.json $S2_ROOT/.config/optionselling/telegram.json
sudo rm -f /tmp/engines-data.tar; ls -la $S2_ROOT/data | grep -E 'desk_|footprint|instruments'"
echo "server 1's copy of the engines' data, as it was: $S1_ROOT/data/backup-engines-$STAMP"

say "server 2: engines and the Bank Nifty exit guard start"
"${SSH2[@]}" "set -e; for k in banknifty finnifty midcpnifty niftynxt50 sensex; do sudo systemctl enable --now --quiet optiondesk-engine-\$k; done
sudo systemctl enable --now --quiet optiondesk-exits-banknifty
sudo systemctl disable --now --quiet caddy || true"
echo "waiting for the engines to answer from server 1 (up to 6 minutes)"
"${SSH1[@]}" "K=\$(sudo cat $S1_KEY_FILE); for i in \$(seq 1 72); do n=0; for p in 8771 8772 8773 8774 8775; do c=\$(curl -s -m 20 -o /dev/null -w '%{http_code}' -H \"X-Desk-Internal: \$K\" http://$S2_PRIVATE:\$p/data/algo); [ \"\$c\" = 200 ] && n=\$((n+1)); done; echo \"\$(date +%H:%M:%S) \$n of 5 engines answer\"; [ \$n = 5 ] && exit 0; sleep 5; done; exit 1" ||
  die "not every engine answers on server 2; server 1's desk is STOPPED: run sudo /usr/local/sbin/engines-switch-back --keep-local-data on server 1"

say "server 1: the desk restarts with its engines on server 2"
"${SSH1[@]}" "set -e
printf '[Service]\nEnvironment=OPTIONSELLING_ENGINES_HOST=$S2_PRIVATE\nEnvironment=OPTIONSELLING_ENGINES_KEY_FILE=$S1_KEY_FILE\n' | sudo tee $DROPIN >/dev/null
sudo systemctl daemon-reload; sudo systemctl start optionselling-desk; sudo systemctl enable --now --quiet optiondesk-engines-sync
for i in \$(seq 1 30); do [ \"\$(curl -s -o /dev/null -w '%{http_code}' -m 5 http://127.0.0.1:8765/login)\" = 200 ] && break; sleep 2; done
curl -s -o /dev/null -w 'desk /login: %{http_code}\n' -m 5 http://127.0.0.1:8765/login
sudo journalctl -u optionselling-desk --since '-2min' --no-pager | grep -E 'index selector|engines on server 2|real orders' | sed 's/^.*optionselling-rs\[[0-9]*\]: //'
pgrep -af -- '--underlying [a-z0-9]* .*ui .*$S1_ROOT/data/desk_' && { echo 'engines still start on server 1'; exit 1; } || echo 'no engine runs on server 1'"
echo "undo: sudo /usr/local/sbin/engines-switch-back   (on server 1)"
say "SWITCHED: engines on server 2"
