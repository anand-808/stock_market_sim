#!/usr/bin/env bash
# Server 2 (run as root): the index engines as services of their own, listening on the private address only.
# Expects in /tmp/engines-setup/: optionselling-rs, trained.tgz, engines.key, sync_recv.sh, common.sh,
# sync.pub (server 1's sync key). Data (databases, sessions, footprints, broker token) is copied separately.
set -euo pipefail
cd /tmp/engines-setup
. ./common.sh
say() { printf -- '-- %s\n' "$*"; }
id desk >/dev/null 2>&1 || useradd --system --home-dir "$S2_ROOT" --shell /usr/sbin/nologin desk
mkdir -p "$S2_ROOT/data/shared" "$S2_ROOT/.config/optionselling/brokers" "$S2_ROOT/optionselling"
install -m 755 optionselling-rs "$S2_ROOT/optionselling-rs.new"
"$S2_ROOT/optionselling-rs.new" --underlying banknifty --help >/dev/null
mv -f "$S2_ROOT/optionselling-rs.new" "$S2_ROOT/optionselling-rs"
rm -rf "$S2_ROOT/optionselling/trained.new" && mkdir -p "$S2_ROOT/optionselling/trained.new"
tar xzf trained.tgz -C "$S2_ROOT/optionselling/trained.new" --strip-components=1
rm -rf "$S2_ROOT/optionselling/trained" && mv "$S2_ROOT/optionselling/trained.new" "$S2_ROOT/optionselling/trained"
install -m 600 engines.key "$S2_KEY_FILE"
printf 'OPTIONSELLING_INTERNAL_KEY=%s\n' "$(tr -d '[:space:]' <engines.key)" >"$S2_ROOT/.config/optionselling/engines.env"
chmod 600 "$S2_ROOT/.config/optionselling/engines.env"
chown -R desk:desk "$S2_ROOT"
chmod 700 "$S2_ROOT/.config/optionselling"
install -m 755 -o root -g root sync_recv.sh /usr/local/sbin/engines-sync-recv
install -m 644 -o root -g root common.sh /usr/local/sbin/engines-common.sh
say "binary $(sha256sum "$S2_ROOT/optionselling-rs" | cut -c1-16), models in $S2_ROOT/optionselling/trained"

unit_common() {
  cat <<UNIT
After=network-online.target
Wants=network-online.target
[Service]
User=desk
Group=desk
WorkingDirectory=$S2_ROOT
Environment=HOME=$S2_ROOT
Environment=TZ=Asia/Kolkata
Environment=MALLOC_ARENA_MAX=2
Environment=OPTIONSELLING_BROKER_STEM=desk
Restart=always
RestartSec=5
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=$S2_ROOT/data $S2_ROOT/.config
UNIT
}
for e in $ENGINES; do
  IFS=: read -r k port _ <<<"$e"
  { printf '[Unit]\nDescription=Option Desk engine %s (server 2, simulator only)\n' "$k"; unit_common
    cat <<UNIT
EnvironmentFile=$S2_ROOT/.config/optionselling/engines.env
Environment=OPTIONSELLING_UNDERLYING=$k
Environment=OPTIONSELLING_INDICES=$ENGINE_INDICES
ExecStart=$S2_ROOT/optionselling-rs --underlying $k --algo-capital 250000 ui --host $S2_PRIVATE --port $port --db $S2_ROOT/data/desk_$k.db --no-login
TimeoutStopSec=20
[Install]
WantedBy=multi-user.target
UNIT
  } >"/etc/systemd/system/optiondesk-engine-$k.service"
done
{ printf '[Unit]\nDescription=Option Desk exit guard (Bank Nifty, server 2)\n'; unit_common
  cat <<UNIT
Environment=OPTIONSELLING_UNDERLYING=banknifty
ExecStart=$S2_ROOT/optionselling-rs --underlying banknifty exit-guard --db $S2_ROOT/data/desk_banknifty.db
[Install]
WantedBy=multi-user.target
UNIT
} >/etc/systemd/system/optiondesk-exits-banknifty.service
systemctl daemon-reload
say "units: $(ls /etc/systemd/system/optiondesk-* | xargs -n1 basename | tr '\n' ' ')"

# firewall: the engine ports from server 1 only (Oracle's security list allows 8770-8779 from it as well)
for e in $ENGINES; do
  IFS=: read -r _ port _ <<<"$e"
  iptables -C INPUT -s "$S1_PRIVATE/32" -p tcp --dport "$port" -m state --state NEW -j ACCEPT -m comment --comment desk-engines 2>/dev/null ||
    iptables -I INPUT 5 -s "$S1_PRIVATE/32" -p tcp --dport "$port" -m state --state NEW -j ACCEPT -m comment --comment desk-engines
done
cp -p /etc/iptables/rules.v4 "/etc/iptables/rules.v4.bak-engines-$(date +%Y%m%d-%H%M%S)"
iptables-save >/etc/iptables/rules.v4
say "firewall: ports $(iptables -S INPUT | grep -c desk-engines) open to $S1_PRIVATE only (saved)"

# server 1's sync key may run engines-sync-recv only, and only from server 1's private address
AK=/home/ubuntu/.ssh/authorized_keys
grep -v 'engines-sync-recv' "$AK" >"$AK.new" || true
printf 'command="sudo -n /usr/local/sbin/engines-sync-recv \\"$SSH_ORIGINAL_COMMAND\\"",from="%s",restrict %s\n' "$S1_PRIVATE" "$(cat sync.pub)" >>"$AK.new"
chown ubuntu:ubuntu "$AK.new"; chmod 600 "$AK.new"; mv -f "$AK.new" "$AK"
say "sync key allowed from $S1_PRIVATE (forced command)"
say "SETUP DONE"
