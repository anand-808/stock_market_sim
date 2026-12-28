#!/usr/bin/env bash
# Server 2 (root), run by deploy/deploy_oracle.sh when the engines run here: the new binary (/tmp/optionselling-rs.new.gz)
# and the indices' model folders (/tmp/optionselling-trained.tgz), then the engines and the Bank Nifty exit guard
# restart. The old binary is kept as optionselling-rs.bak-<stamp>.
set -euo pipefail
. /usr/local/sbin/engines-common.sh
STAMP="$(date +%Y%m%d-%H%M%S)"
say() { printf -- '-- %s\n' "$*"; }

# Next 50 is off the desk since 27 Dec 2026: its engine stops for good and everything it recorded stays where it is.
# With a trade still open in it (its own risk snapshot says so), or no word on that, nothing here is touched.
R=niftynxt50 R_SNAP="$S2_ROOT/data/shared/risk_next_50.json" RETIRE=""
if grep -q "$R:" /usr/local/sbin/engines-common.sh && [ -f "/etc/systemd/system/optiondesk-engine-$R.service" ]; then
  # a running engine writes it every half minute, so an old one says nothing
  open="$(find "$R_SNAP" -mmin -10 -exec grep -oE '"open": *[0-9]+' {} + 2>/dev/null | grep -oE '[0-9]+$' | head -n1 || true)"
  if [ -z "$open" ]; then
    echo "STOPPED: can't tell whether the Next 50 desk has open trades ($R_SNAP). Nothing changed. Look at them first, or run the deploy with RETIRE_ANYWAY=1" >&2
    [ "${RETIRE_ANYWAY:-0}" = 1 ] || exit 1
  elif [ "$open" != 0 ] && [ "${RETIRE_ANYWAY:-0}" != 1 ]; then
    echo "STOPPED: the Next 50 desk still has $open open paper trade(s). Nothing changed. Close them on the desk first" >&2; exit 1
  fi
  RETIRE=1
fi
ENGINES="$(tr ' ' '\n' <<<"$ENGINES" | grep -v "^$R:" | tr '\n' ' ' | sed 's/ *$//')"
gunzip -c /tmp/optionselling-rs.new.gz >"$S2_ROOT/optionselling-rs.new"
chmod 755 "$S2_ROOT/optionselling-rs.new"
"$S2_ROOT/optionselling-rs.new" --underlying banknifty --help >/dev/null
cp -p "$S2_ROOT/optionselling-rs" "$S2_ROOT/optionselling-rs.bak-$STAMP"
chown desk:desk "$S2_ROOT/optionselling-rs.new"
mv -f "$S2_ROOT/optionselling-rs.new" "$S2_ROOT/optionselling-rs"
T="$S2_ROOT/optionselling/trained"
if [ -s /tmp/optionselling-trained.tgz ]; then
  rm -rf /tmp/optionselling-trained && mkdir -p /tmp/optionselling-trained
  tar xzf /tmp/optionselling-trained.tgz -C /tmp/optionselling-trained
  mkdir -p "$S2_ROOT/backup-$STAMP"
  for e in $ENGINES; do
    IFS=: read -r k _ _ <<<"$e"
    [ -d "/tmp/optionselling-trained/trained/$k" ] || continue
    [ -d "$T/$k" ] && cp -a "$T/$k" "$S2_ROOT/backup-$STAMP/trained-$k"
    rm -rf "$T/$k.new" && cp -a "/tmp/optionselling-trained/trained/$k" "$T/$k.new" && rm -rf "$T/$k" && mv "$T/$k.new" "$T/$k"
  done
  chown -R desk:desk "$T"
  say "models: index folders updated in $T (old ones in $S2_ROOT/backup-$STAMP)"
fi
# INDstocks allows the shared login 5 calls a second. This server takes 2 of them and server 1 takes 2, which is what a
# machine without this file takes (rust/crates/feeds/src/pace.rs). The fifth stays free: with 3 and 2 small delays on the
# way put a sixth call into some seconds, and about 700 option chains were refused on 28 Dec 2026 (REQUEST_LIMIT.md)
echo 2 >"$S2_ROOT/data/shared/indstocks_share"
chown desk:desk "$S2_ROOT/data/shared/indstocks_share"
if [ -n "$RETIRE" ]; then
  systemctl disable --now --quiet "optiondesk-engine-$R" # it saves its session as it stops
  cp -p /usr/local/sbin/engines-common.sh "/usr/local/sbin/engines-common.sh.bak-$STAMP"
  sed -i -E "s/ $R:[0-9]+:[a-z0-9_]+//; s/,$R//" /usr/local/sbin/engines-common.sh
  mv -f "$R_SNAP" "$R_SNAP.retired-$STAMP"
  say "Next 50: engine off, its records kept in $S2_ROOT/data (desk_$R.*). Back on: sudo cp -p /usr/local/sbin/engines-common.sh.bak-$STAMP /usr/local/sbin/engines-common.sh && sudo systemctl enable --now optiondesk-engine-$R"
fi
units=()
for e in $ENGINES; do IFS=: read -r k _ _ <<<"$e"; units+=("optiondesk-engine-$k"); done
systemctl restart "${units[@]}" optiondesk-exits-banknifty
for e in $ENGINES; do
  IFS=: read -r k port _ <<<"$e"
  for _ in $(seq 1 120); do ss -ltn | grep -q "$S2_PRIVATE:$port " && break; sleep 2; done
  ss -ltn | grep -q "$S2_PRIVATE:$port " && say "$k listens on $S2_PRIVATE:$port" || { say "$k does NOT listen on $S2_PRIVATE:$port"; exit 1; }
done
say "server 2: binary $(sha256sum "$S2_ROOT/optionselling-rs" | cut -c1-16) (old: $S2_ROOT/optionselling-rs.bak-$STAMP)"
say "to roll server 2 back later: sudo install -o desk -g desk -m 755 $S2_ROOT/optionselling-rs.bak-$STAMP $S2_ROOT/optionselling-rs && sudo systemctl restart ${units[*]} optiondesk-exits-banknifty"
say "SERVER 2 DONE"
