#!/usr/bin/env bash
# Server 2 (root), run by deploy/deploy_oracle.sh when the engines run here: the new binary (/tmp/optionselling-rs.new.gz)
# and the indices' model folders (/tmp/optionselling-trained.tgz), then the engines and the Bank Nifty exit guard
# restart. The old binary is kept as optionselling-rs.bak-<stamp>.
set -euo pipefail
. /usr/local/sbin/engines-common.sh
STAMP="$(date +%Y%m%d-%H%M%S)"
say() { printf -- '-- %s\n' "$*"; }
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
# INDstocks allows the shared login 5 calls a second. This server, with five engines and the recorders, takes 3 of them;
# server 1 takes 2, which is what a machine without this file takes (rust/crates/feeds/src/pace.rs)
echo 3 >"$S2_ROOT/data/shared/indstocks_share"
chown desk:desk "$S2_ROOT/data/shared/indstocks_share"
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
