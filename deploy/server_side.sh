#!/usr/bin/env bash
# The server half of deploy/deploy_oracle.sh (run there as root with SERVICE, EXITS, BN_CAPITAL, INDICES set).
# One desk: the Nifty desk runs Bank Nifty and the listed indices inside it; the separate Bank Nifty desk is retired.
# Expects the new binary at /tmp/optionselling-rs.new.gz.
set -euo pipefail
SERVICE="${SERVICE:-optionselling-desk}"
EXITS="${EXITS:-optionselling-exits}"
INDICES="${INDICES:-sensex,finnifty,midcpnifty}"
case "$INDICES" in *[!a-z0-9,]*) printf 'STOPPED: INDICES: index keys separated by commas\n' >&2; exit 1 ;; esac
BN_CAPITAL="${BN_CAPITAL:-250000}"
BN_SERVICE="${SERVICE}-banknifty"
BN_EXITS="${EXITS}-banknifty"
STAMP="$(date +%Y%m%d-%H%M%S)"
CADDYFILE="${CADDYFILE:-/etc/caddy/Caddyfile}"
say() { printf -- '-- %s\n' "$*"; }
die() { printf 'STOPPED: %s\n' "$*" >&2; exit 1; }

argv_of() {  # the ExecStart command line of a unit, as systemd runs it
  systemctl show "$1" -p ExecStart --value | sed -n 's/.*argv\[\]=\([^;]*\);.*/\1/p' | head -n1 | sed 's/ *$//'
}
fragment_of() { systemctl show "$1" -p FragmentPath --value; }

systemctl cat "$SERVICE" >/dev/null 2>&1 || die "no systemd unit $SERVICE (pass the service name as the second argument)"
read -r -a DESK_ARGV <<<"$(argv_of "$SERVICE")"
[ "${#DESK_ARGV[@]}" -gt 0 ] || die "could not read ExecStart of $SERVICE"
BIN_PATH="${DESK_ARGV[0]}"
case "$(basename "$BIN_PATH")" in
  optionselling-rs*) ;;
  *) die "$SERVICE runs $BIN_PATH, not the Rust desk; set it up as rust/README.md says first" ;;
esac

# the Nifty desk's database (--db X or --db=X)
DB=""
for ((i = 1; i < ${#DESK_ARGV[@]}; i++)); do
  case "${DESK_ARGV[$i]}" in
    --db) DB="${DESK_ARGV[$((i + 1))]:-}" ;;
    --db=*) DB="${DESK_ARGV[$i]#--db=}" ;;
  esac
done
[ -n "$DB" ] || die "$SERVICE has no --db argument"
DATA_DIR="$(dirname "$DB")"
STEM="$(basename "$DB")"; STEM="${STEM%.*}"
BN_DB="$DATA_DIR/${STEM}_banknifty.db"
say "Nifty desk: $BIN_PATH, db $DB; Bank Nifty (inside it) db $BN_DB; other indices: $INDICES"
# engines on server 2 (deploy/engines_server2): the desk starts none here and the Bank Nifty exit guard runs there
SPLIT=0
[ -f "/etc/systemd/system/$SERVICE.service.d/70-engines-server2.conf" ] && SPLIT=1
[ "$SPLIT" = 1 ] && say "engines on server 2: Bank Nifty and $INDICES run there; this server's Bank Nifty exit guard stays off"

# ---- the new binary
NEW="$BIN_PATH.new"
gunzip -c /tmp/optionselling-rs.new.gz >"$NEW"
chmod 755 "$NEW"
"$NEW" --underlying banknifty --algo-capital "$BN_CAPITAL" --help >/dev/null || die "the new binary does not run on this server"
mkdir -p "$DATA_DIR/backup-$STAMP"

# ---- backups
say "backup: $BIN_PATH.bak-$STAMP and $DATA_DIR/backup-$STAMP/"
cp -p "$BIN_PATH" "$BIN_PATH.bak-$STAMP"
mkdir -p "$DATA_DIR/backup-$STAMP"
for f in "$DATA_DIR"/*.db; do
  [ -e "$f" ] || continue
  if command -v sqlite3 >/dev/null; then sqlite3 "$f" ".backup '$DATA_DIR/backup-$STAMP/$(basename "$f")'"; else cp -p "$f" "$DATA_DIR/backup-$STAMP/"; fi
done
cp -p "$DATA_DIR"/*.json "$DATA_DIR/backup-$STAMP/" 2>/dev/null || true
chown -R --reference="$DATA_DIR" "$DATA_DIR/backup-$STAMP"
mv -f "$NEW" "$BIN_PATH"

# ---- models for the new indices (nothing of theirs is built into the binary): their folders go into the desk's
# trained folder, the old ones backed up; Nifty's and Bank Nifty's files there are left as they are
WD="$(systemctl show "$SERVICE" -p WorkingDirectory --value)"
TDIR=""
for kv in $(systemctl show "$SERVICE" -p Environment --value); do case "$kv" in OPTIONSELLING_TRAINED_DIR=*) TDIR="${kv#*=}" ;; esac; done
if [ -z "$TDIR" ]; then
  for c in "$WD/optionselling/trained" "$WD/python/optionselling/trained" "$(dirname "$BIN_PATH")/trained"; do
    [ -n "$WD" ] || [ "$c" = "$(dirname "$BIN_PATH")/trained" ] || continue
    [ -d "$c" ] && { TDIR="$c"; break; }
  done
fi
if [ -s /tmp/optionselling-trained.tgz ]; then
  rm -rf /tmp/optionselling-trained && mkdir -p /tmp/optionselling-trained
  tar xzf /tmp/optionselling-trained.tgz -C /tmp/optionselling-trained
  if [ -z "$TDIR" ]; then
    # no trained folder on the server yet: the whole folder next to the binary (the same files as built in)
    TDIR="$(dirname "$BIN_PATH")/trained"
    cp -a /tmp/optionselling-trained/trained "$TDIR"
    say "models: $TDIR (new)"
  else
    for k in ${INDICES//,/ }; do
      [ -d "/tmp/optionselling-trained/trained/$k" ] || continue
      [ -d "$TDIR/$k" ] && cp -a "$TDIR/$k" "$DATA_DIR/backup-$STAMP/trained-$k"
      rm -rf "$TDIR/$k.new" && cp -a "/tmp/optionselling-trained/trained/$k" "$TDIR/$k.new"
      rm -rf "$TDIR/$k" && mv "$TDIR/$k.new" "$TDIR/$k"
    done
    chown -R --reference="$TDIR" "$TDIR"
    say "models: $INDICES folders in $TDIR"
  fi
else
  say "WARNING: no models archive came with this deploy; $INDICES run without their models"
fi

# ---- Nifty: unchanged flags, the memory setting, and one desk (Bank Nifty and the listed indices inside it)
for u in "$SERVICE" "$EXITS"; do
  systemctl cat "$u" >/dev/null 2>&1 || continue
  mkdir -p "/etc/systemd/system/$u.service.d"
  printf '[Service]\nEnvironment=MALLOC_ARENA_MAX=2\n' >"/etc/systemd/system/$u.service.d/50-malloc.conf"
done
ONE_DESK="/etc/systemd/system/$SERVICE.service.d/60-one-desk.conf"
HAD_ONE_DESK=0
[ -f "$ONE_DESK" ] && { HAD_ONE_DESK=1; cp -p "$ONE_DESK" "$DATA_DIR/backup-$STAMP/"; }
printf '[Service]\nEnvironment=OPTIONSELLING_INDICES=%s\nEnvironment=OPTIONSELLING_ALGO_CAPITAL_BANKNIFTY=%s\n' "$INDICES" "$BN_CAPITAL" \
  >"/etc/systemd/system/$SERVICE.service.d/60-one-desk.conf"
# the trade manager: it acts on Profile 6's Nifty multi-day paper trades (each has a copy on the old exits) and only
# writes down what it would do on Profiles 1 to 5. Delete this file and restart to switch it off: open trades then go on
# by the old exits, from the stop and target they have.
printf '[Service]\nEnvironment=OPTIONDESK_MASTER_WATCH=1\n' >"/etc/systemd/system/$SERVICE.service.d/70-master-watch.conf"

# the Main algo: one paper book over every index, on this desk alone (rust/crates/app/src/main_algo.rs). Its Telegram
# messages and the phone widget take the place of the profiles'. MAIN_ALGO=0 leaves it off; its book stays in the database.
MAIN_CONF="/etc/systemd/system/$SERVICE.service.d/90-main-algo.conf"
HAD_MAIN=0
[ -f "$MAIN_CONF" ] && HAD_MAIN=1
if [ "${MAIN_ALGO:-1}" = 1 ]; then printf '[Service]\nEnvironment=OPTIONSELLING_MAIN_ALGO=1\n' >"$MAIN_CONF"; else rm -f "$MAIN_CONF"; fi

# the guarded login, on this desk alone: every login saved and told on Telegram, and none without the browser's location
# (rust/crates/misc/src/login_guard.rs). LOGIN_GUARD=0 leaves it off. Bharat's desk is another unit and is not touched.
GUARD_CONF="/etc/systemd/system/$SERVICE.service.d/80-login-guard.conf"
HAD_GUARD=0
[ -f "$GUARD_CONF" ] && HAD_GUARD=1
if [ "${LOGIN_GUARD:-1}" = 1 ]; then
  printf '[Service]\nEnvironment=OPTIONSELLING_LOGIN_GUARD=1\n' >"$GUARD_CONF"
  # the names Caddy sends to another person's desk: Anand's guest account can't be called one of them
  if [ -r "$CADDYFILE" ]; then
    OTHERS="$(grep -v '^[[:space:]]*#' "$CADDYFILE" | grep -oE '(user|session)=[^A-Za-z0-9]{0,3}[A-Za-z0-9_-]+' | sed -E 's/^.*[^A-Za-z0-9_-]//' | sort -u | paste -sd, -)" || OTHERS=""
    if [ -n "$OTHERS" ]; then printf 'Environment=OPTIONSELLING_OTHER_LOGINS=%s\n' "$OTHERS" >>"$GUARD_CONF"; fi
  fi
else
  rm -f "$GUARD_CONF"
fi

# ---- the separate Bank Nifty desk is retired: the Nifty desk's Bank Nifty engine uses the same database
# (<stem>_banknifty.db), footprint folder and broker files, so positions and history carry on
BN_WAS_ON=0
if [ -f "/etc/systemd/system/$BN_SERVICE.service" ]; then
  BN_WAS_ON=1
  cp -p "/etc/systemd/system/$BN_SERVICE.service" "$DATA_DIR/backup-$STAMP/"
  [ -d "/etc/systemd/system/$BN_SERVICE.service.d" ] && cp -rp "/etc/systemd/system/$BN_SERVICE.service.d" "$DATA_DIR/backup-$STAMP/"
fi

# ---- Bank Nifty exit guard: kept (or made) on the same database
make_exits_unit() {  # nifty-exits-unit bn-exits-unit
  local src="$1" dst="$2" frag
  frag="$(fragment_of "$src")"
  [ -f "$frag" ] || die "no unit file for $src"
  sed -e "s|^Description=.*|Description=Option Desk exit guard (Bank Nifty)|" "$frag" >"/etc/systemd/system/$dst.service"
  mkdir -p "/etc/systemd/system/$dst.service.d"
  if [ -d "/etc/systemd/system/$src.service.d" ]; then
    for c in "/etc/systemd/system/$src.service.d"/*.conf; do
      [ -e "$c" ] && cp -p "$c" "/etc/systemd/system/$dst.service.d/"
    done
  fi
  cat >"/etc/systemd/system/$dst.service.d/zz-banknifty.conf" <<UNIT
[Service]
Environment=MALLOC_ARENA_MAX=2
Environment=OPTIONSELLING_BROKER_STEM=$STEM
Environment=OPTIONSELLING_UNDERLYING=banknifty
ExecStart=
ExecStart=$BIN_PATH --underlying banknifty exit-guard --db $BN_DB
UNIT
}
[ "$SPLIT" = 1 ] || { systemctl cat "$EXITS" >/dev/null 2>&1 && make_exits_unit "$EXITS" "$BN_EXITS"; }

# ---- Caddy: the old cookie route to the Bank Nifty desk goes (the Nifty desk answers for Bank Nifty now)
CADDY_CHANGED=0
if [ -f "$CADDYFILE" ] && command -v caddy >/dev/null && grep -q '@banknifty' "$CADDYFILE"; then
  cp -p "$CADDYFILE" "$CADDYFILE.bak-$STAMP"
  grep -v -E '^[[:space:]]*(@banknifty[[:space:]]|reverse_proxy[[:space:]]+@banknifty[[:space:]])' "$CADDYFILE.bak-$STAMP" >"$CADDYFILE"
  if ! caddy validate --config "$CADDYFILE" --adapter caddyfile >/tmp/caddy-validate.log 2>&1; then
    cp -p "$CADDYFILE.bak-$STAMP" "$CADDYFILE"
    cat /tmp/caddy-validate.log >&2
    if [ "$HAD_ONE_DESK" = 1 ]; then cp -p "$DATA_DIR/backup-$STAMP/60-one-desk.conf" "$ONE_DESK"; else rm -f "$ONE_DESK"; fi
    die "the Caddy change did not validate; Caddyfile restored and the one-desk setting taken back, nothing restarted (the new binary is installed, old one at $BIN_PATH.bak-$STAMP)"
  fi
  CADDY_CHANGED=1
  say "Caddy: Bank Nifty route removed (backup $CADDYFILE.bak-$STAMP)"
fi

# ---- Caddy: a "Permissions-Policy: geolocation=()" header would keep every browser from giving the login its location
if [ -f "$GUARD_CONF" ] && [ -f "$CADDYFILE" ] && command -v caddy >/dev/null && grep -q 'geolocation=()' "$CADDYFILE"; then
  [ "$CADDY_CHANGED" = 1 ] || cp -p "$CADDYFILE" "$CADDYFILE.bak-$STAMP"
  cp -p "$CADDYFILE" "$CADDYFILE.before-geo-$STAMP"
  sed 's/geolocation=()/geolocation=(self)/g' "$CADDYFILE.before-geo-$STAMP" >"$CADDYFILE"
  if caddy validate --config "$CADDYFILE" --adapter caddyfile >/tmp/caddy-validate.log 2>&1; then
    CADDY_CHANGED=1
    say "Caddy: the desk's own pages may ask for the location (backup $CADDYFILE.bak-$STAMP)"
  else
    cat "$CADDYFILE.before-geo-$STAMP" >"$CADDYFILE"
    rm -f "$GUARD_CONF"
    say "WARNING: Caddy blocks the location and the change did not validate; the Caddyfile is as it was and the guarded login stays OFF"
  fi
  rm -f "$CADDYFILE.before-geo-$STAMP"
fi

# ---- restart: the old Bank Nifty desk stops first, so its database never has two desks on it
systemctl daemon-reload
if systemctl cat "$BN_SERVICE" >/dev/null 2>&1; then
  systemctl disable --now --quiet "$BN_SERVICE" || true
  rm -f "/etc/systemd/system/$BN_SERVICE.service"; rm -rf "/etc/systemd/system/$BN_SERVICE.service.d"
  systemctl daemon-reload
  say "separate Bank Nifty desk $BN_SERVICE stopped and removed (unit saved in $DATA_DIR/backup-$STAMP/)"
fi
systemctl restart "$SERVICE"
systemctl cat "$EXITS" >/dev/null 2>&1 && systemctl restart "$EXITS"
if [ "$SPLIT" = 0 ] && systemctl cat "$BN_EXITS" >/dev/null 2>&1; then systemctl enable --quiet "$BN_EXITS"; systemctl restart "$BN_EXITS"; fi
[ "$CADDY_CHANGED" = 1 ] && { systemctl reload caddy 2>/dev/null || systemctl restart caddy 2>/dev/null || true; }

port_of() { local p=""; for ((i = 1; i < ${#DESK_ARGV[@]}; i++)); do case "${DESK_ARGV[$i]}" in --port) p="${DESK_ARGV[$((i + 1))]}" ;; --port=*) p="${DESK_ARGV[$i]#--port=}" ;; esac; done; echo "${p:-8765}"; }
NIFTY_PORT="$(port_of)"
ok=1
code=000
for _ in $(seq 1 30); do
  code="$(curl -s -o /dev/null -w '%{http_code}' --max-time 5 "http://127.0.0.1:$NIFTY_PORT/login" || true)"
  [ "$code" = 200 ] && break
  sleep 2
done
if [ "$code" = 200 ] && systemctl is-active --quiet "$SERVICE"; then
  say "desk OK on 127.0.0.1:$NIFTY_PORT ($(systemctl show "$SERVICE" -p MainPID --value | xargs -I{} ps -o rss= -p {} | awk '{printf "%.0f MB", $1/1024}'))"
else
  ok=0; say "desk NOT answering on 127.0.0.1:$NIFTY_PORT (HTTP $code)"
  journalctl -u "$SERVICE" -n 30 --no-pager >&2 || true
fi
if [ "$SPLIT" = 1 ]; then
  sleep 3
  if pgrep -f -- "--underlying [a-z0-9]* .*ui .*$DATA_DIR/${STEM}_" >/dev/null; then
    ok=0; say "an engine started on this server although the engines run on server 2"
  elif [ "$(journalctl -u "$SERVICE" --since "-3min" --no-pager | grep -c "(engines on server 2)")" -gt 0 ]; then
    say "the desk forwards Bank Nifty and $INDICES to server 2"
  else
    ok=0; say "the desk did not report its engines on server 2"
    journalctl -u "$SERVICE" -n 30 --no-pager >&2 || true
  fi
else
for _ in $(seq 1 15); do pgrep -f -- "--underlying banknifty .*ui .*$(basename "$BN_DB")" >/dev/null && break; sleep 2; done
if pgrep -f -- "--underlying banknifty .*ui .*$(basename "$BN_DB")" >/dev/null; then
  say "Bank Nifty runs inside the desk (database $BN_DB)"
else
  ok=0; say "Bank Nifty did not start inside the desk"
  journalctl -u "$SERVICE" -n 30 --no-pager >&2 || true
fi
fi
if [ -f "$GUARD_CONF" ]; then
  if curl -s --max-time 5 "http://127.0.0.1:$NIFTY_PORT/auth/status" | grep -q '"guard": true'; then
    say "guarded login on. If the location, the phone or a block keeps you out, on this server: sudo $BIN_PATH login-pass --db $DB"
  else
    ok=0; say "the desk did not switch the guarded login on"
  fi
  systemctl is-active --quiet optionselling-preview 2>/dev/null &&
    say "NOTE: the preview desk is running with a copy of this login and sends no alerts; take it down with deploy/deploy_preview.sh <host> remove" || true
else
  say "guarded login off"
fi
if pgrep -af -- "--underlying [a-z0-9]* " | grep -v exit-guard | grep -q -- '--allow-live-orders'; then
  ok=0; say "an index inside the desk has --allow-live-orders: not expected"
fi
ROLLBACK="sudo install -m 755 $BIN_PATH.bak-$STAMP $BIN_PATH"
# a desk that already ran the other indices keeps its list of them
if [ "$HAD_ONE_DESK" = 1 ]; then ROLLBACK="$ROLLBACK && sudo cp -p $DATA_DIR/backup-$STAMP/60-one-desk.conf $ONE_DESK"; else ROLLBACK="$ROLLBACK && sudo rm -f $ONE_DESK"; fi
ROLLBACK="$ROLLBACK && sudo rm -f /etc/systemd/system/$SERVICE.service.d/70-master-watch.conf"
[ "$HAD_GUARD" = 1 ] || ROLLBACK="$ROLLBACK && sudo rm -f $GUARD_CONF"
[ "$HAD_MAIN" = 1 ] || ROLLBACK="$ROLLBACK && sudo rm -f $MAIN_CONF"
[ "$BN_WAS_ON" = 1 ] && ROLLBACK="$ROLLBACK && sudo cp -rp $DATA_DIR/backup-$STAMP/$BN_SERVICE.service* /etc/systemd/system/"
[ "$CADDY_CHANGED" = 1 ] && ROLLBACK="$ROLLBACK && sudo cp -p $CADDYFILE.bak-$STAMP $CADDYFILE"
ROLLBACK="$ROLLBACK && sudo systemctl daemon-reload && sudo systemctl restart $SERVICE"
[ "$BN_WAS_ON" = 1 ] && ROLLBACK="$ROLLBACK && sudo systemctl enable --now $BN_SERVICE"
[ "$CADDY_CHANGED" = 1 ] && ROLLBACK="$ROLLBACK && sudo systemctl reload caddy"
[ "$ok" = 1 ] || die "the desk did not come up fully. To roll back: $ROLLBACK"
say "Nifty live-order flag unchanged: $(printf '%s\n' "${DESK_ARGV[@]}" | grep -qx -- --allow-live-orders && echo 'ON (as before)' || echo 'off (as before)')"
say "one desk: Nifty, Bank Nifty (simulator only, algo capital Rs $BN_CAPITAL) and $INDICES (simulator only)"
say "to roll back later: $ROLLBACK"
[ "$SPLIT" = 1 ] && say "server 2 is rolled back on its own, with the line it printed above; do server 2 first, then this one"
say "SERVER DONE"
