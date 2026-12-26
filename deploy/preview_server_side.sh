#!/usr/bin/env bash
# The server half of deploy/deploy_preview.sh (run there as root). It sets up a preview desk next to the live one.
# The live desk is only read: its unit, binary, database, broker files and Caddy routes are left as they are, and
# the script checks at the end that the live binary is the same file and the live units still run.
# Expects /tmp/optionselling-preview.new.gz and /tmp/optionselling-preview-trained.tgz (not for ACTION=remove).
set -euo pipefail
ACTION="${ACTION:-deploy}"
LIVE_SERVICE="${LIVE_SERVICE:-optionselling-desk}"
PREVIEW_PORT="${PREVIEW_PORT:-8771}"
PREVIEW_INDICES="${PREVIEW_INDICES:-sensex,finnifty,midcpnifty,niftynxt50}"
PREVIEW_DATA="${PREVIEW_DATA:-copy}"
PREVIEW_HOST="${PREVIEW_HOST:?PREVIEW_HOST}"
LIVE_HOST="${LIVE_HOST:-}"
CADDYFILE="${CADDYFILE:-/etc/caddy/Caddyfile}"

ROOT=/opt/optionselling-preview
P=optionselling-preview                 # unit names: all start with this, none is a live unit
UNITS=("$P" "$P-exits" "$P-banknifty-exits")
OLD_UNITS=("$P-banknifty")             # the separate Bank Nifty desk of the two-desk preview: removed
BEGIN_MARK="# BEGIN option-desk-preview (deploy/deploy_preview.sh)"
END_MARK="# END option-desk-preview"
STAMP="$(date +%Y%m%d-%H%M%S)"
say() { printf -- '-- %s\n' "$*"; }
die() { printf 'STOPPED: %s\n' "$*" >&2; exit 1; }

case "$LIVE_SERVICE" in "$P" | "$P"-*) die "DESK_SERVICE must be the live desk, not a preview unit" ;; esac

# ---- Caddy: the preview's own site block, between the markers (the rest of the Caddyfile is copied as it is)
caddy_strip() {  # Caddyfile without the preview block, to stdout
  awk -v b="$BEGIN_MARK" -v e="$END_MARK" '$0 == b { skip = 1; next } $0 == e { skip = 0; next } skip != 1 { print }' "$1" |
    sed -e :a -e '/^\n*$/{$d;N;ba' -e '}'   # and no trailing blank lines, so repeated deploys do not add any
}
caddy_apply() {  # new-file -> validate, install, reload; on any failure the old Caddyfile is put back
  local new="$1"
  if ! caddy validate --config "$new" --adapter caddyfile >/tmp/caddy-preview-validate.log 2>&1; then
    cat /tmp/caddy-preview-validate.log >&2
    rm -f "$new"
    die "the Caddy change did not validate; the Caddyfile was not changed"
  fi
  cp -p "$CADDYFILE" "$CADDYFILE.bak-preview-$STAMP"
  cat "$new" >"$CADDYFILE"
  rm -f "$new"
  if ! systemctl reload caddy; then
    cp -p "$CADDYFILE.bak-preview-$STAMP" "$CADDYFILE"
    systemctl reload caddy || true
    die "Caddy did not take the new config; the old Caddyfile is back (backup $CADDYFILE.bak-preview-$STAMP)"
  fi
  say "Caddy reloaded (backup $CADDYFILE.bak-preview-$STAMP)"
}
have_caddy() { [ -f "$CADDYFILE" ] && command -v caddy >/dev/null; }

# ---------------------------------------------------------------- remove
if [ "$ACTION" = remove ]; then
  for u in "${UNITS[@]}" "${OLD_UNITS[@]}"; do
    systemctl disable --now --quiet "$u" 2>/dev/null || true
    rm -f "/etc/systemd/system/$u.service"
    rm -rf "/etc/systemd/system/$u.service.d"
  done
  systemctl daemon-reload
  if have_caddy && grep -qxF "$BEGIN_MARK" "$CADDYFILE"; then
    NEW="$(mktemp /tmp/Caddyfile.preview.XXXXXX)"
    caddy_strip "$CADDYFILE" >"$NEW"
    caddy_apply "$NEW"
  fi
  say "preview removed; its data is still in $ROOT (delete that folder yourself when you no longer want it)"
  say "SERVER DONE"
  exit 0
fi

# ---------------------------------------------------------------- read the live desk (read only)
argv_of() { systemctl show "$1" -p ExecStart --value | sed -n 's/.*argv\[\]=\([^;]*\);.*/\1/p' | head -n1 | sed 's/ *$//'; }
env_of() { systemctl show "$1" -p Environment --value; }
systemctl cat "$LIVE_SERVICE" >/dev/null 2>&1 || die "no systemd unit $LIVE_SERVICE (set DESK_SERVICE to the live desk's unit)"
read -r -a LIVE_ARGV <<<"$(argv_of "$LIVE_SERVICE")"
[ "${#LIVE_ARGV[@]}" -gt 1 ] || die "could not read ExecStart of $LIVE_SERVICE"
LIVE_BIN="${LIVE_ARGV[0]}"
case "$(basename "$LIVE_BIN")" in optionselling-rs*) ;; *) die "$LIVE_SERVICE runs $LIVE_BIN, not the Rust desk" ;; esac
LIVE_SHA_BEFORE="$(sha256sum "$LIVE_BIN" | cut -d' ' -f1)"

# split the live command line: global flags before "ui", the ui command's flags after it
UI_AT=-1
for ((i = 1; i < ${#LIVE_ARGV[@]}; i++)); do [ "${LIVE_ARGV[$i]}" = ui ] && { UI_AT=$i; break; }; done
[ "$UI_AT" -gt 0 ] || die "$LIVE_SERVICE does not run the ui command"
flag_value() {  # name, then the words to search; prints the value of --name X / --name=X
  local name="$1"; shift
  local words=("$@") j
  for ((j = 0; j < ${#words[@]}; j++)); do
    case "${words[$j]}" in
      "--$name") echo "${words[$((j + 1))]:-}"; return ;;
      "--$name="*) echo "${words[$j]#--"$name"=}"; return ;;
    esac
  done
}
LIVE_GLOBALS=("${LIVE_ARGV[@]:1:$((UI_AT - 1))}")
LIVE_UI=("${LIVE_ARGV[@]:$((UI_AT + 1))}")
LIVE_DB="$(flag_value db "${LIVE_UI[@]}")"
[ -n "$LIVE_DB" ] || die "$LIVE_SERVICE has no --db argument"
LIVE_DATA_DIR="$(dirname "$LIVE_DB")"
LIVE_STEM="$(basename "$LIVE_DB")"; LIVE_STEM="${LIVE_STEM%.*}"
LIVE_PORT="$(flag_value port "${LIVE_UI[@]}")"; LIVE_PORT="${LIVE_PORT:-8765}"
LIVE_CONFIG="$(flag_value config "${LIVE_GLOBALS[@]}")"
LIVE_LOGIN_FILE="$(flag_value login-file "${LIVE_UI[@]}")"
LIVE_BN_PORT=""
LIVE_BN_CAPITAL=""
if systemctl cat "$LIVE_SERVICE-banknifty" >/dev/null 2>&1; then
  read -r -a BN_ARGV <<<"$(argv_of "$LIVE_SERVICE-banknifty")"
  LIVE_BN_PORT="$(flag_value port "${BN_ARGV[@]}")"
  LIVE_BN_CAPITAL="$(flag_value algo-capital "${BN_ARGV[@]}")"
fi
LIVE_USER="$(systemctl show "$LIVE_SERVICE" -p User --value)"; LIVE_USER="${LIVE_USER:-root}"
LIVE_GROUP="$(systemctl show "$LIVE_SERVICE" -p Group --value)"
[ -n "$LIVE_GROUP" ] || LIVE_GROUP="$(id -gn "$LIVE_USER")"
LIVE_HOME="$(getent passwd "$LIVE_USER" | cut -d: -f6)"
LIVE_SECRETS="$LIVE_HOME/.config/optionselling"
LIVE_LOGIN_ENV_USER=""; LIVE_LOGIN_ENV_HASH=""; LIVE_LOGIN_ENV_FILE=""; LIVE_CAPITAL_ENV=()
for kv in $(env_of "$LIVE_SERVICE"); do
  case "$kv" in
    OPTIONSELLING_SECRETS_DIR=*) LIVE_SECRETS="${kv#*=}" ;;
    OPTIONSELLING_DESK_LOGIN=*) LIVE_LOGIN_ENV_FILE="${kv#*=}" ;;
    OPTIONSELLING_DESK_USER=*) LIVE_LOGIN_ENV_USER="${kv#*=}" ;;
    OPTIONSELLING_DESK_PASSWORD_HASH=*) LIVE_LOGIN_ENV_HASH="${kv#*=}" ;;
    OPTIONSELLING_ALGO_CAPITAL*=*) LIVE_CAPITAL_ENV+=("$kv") ;;
  esac
done
LIVE_SECRETS="${LIVE_SECRETS/#\~/$LIVE_HOME}"
say "live desk (read only): $LIVE_BIN as $LIVE_USER, port $LIVE_PORT${LIVE_BN_PORT:+, Bank Nifty port $LIVE_BN_PORT}, db $LIVE_DB"

# ---- checks before anything is changed
[ "$PREVIEW_PORT" != "$LIVE_PORT" ] && [ "$PREVIEW_PORT" != "$LIVE_BN_PORT" ] || die "port $PREVIEW_PORT is a live desk's port"
case "$ROOT/" in "$LIVE_DATA_DIR/"*) die "the live data folder is inside $ROOT" ;; esac
case "$LIVE_DATA_DIR/" in "$ROOT/"*) die "the live data folder is inside $ROOT" ;; esac
[ -s /tmp/optionselling-preview.new.gz ] || die "missing /tmp/optionselling-preview.new.gz"
[ -s /tmp/optionselling-preview-trained.tgz ] || die "missing /tmp/optionselling-preview-trained.tgz"

# ---- stop the old preview (if any), then the ports must be free
for u in "${UNITS[@]}"; do systemctl stop "$u" 2>/dev/null || true; done
for u in "${OLD_UNITS[@]}"; do
  systemctl disable --now --quiet "$u" 2>/dev/null || true
  rm -f "/etc/systemd/system/$u.service"; rm -rf "/etc/systemd/system/$u.service.d"
done
port_busy() { ss -ltnH "sport = :$1" 2>/dev/null | grep -q .; }
port_busy "$PREVIEW_PORT" && die "port $PREVIEW_PORT is in use by another program (set PREVIEW_PORT)"

# ---- folders, binary, models
mkdir -p "$ROOT/bin" "$ROOT/data" "$ROOT/home/.config/optionselling/brokers"
BIN="$ROOT/bin/optionselling-rs"
gunzip -c /tmp/optionselling-preview.new.gz >"$BIN.new"
chmod 755 "$BIN.new"
"$BIN.new" --underlying banknifty --help >/dev/null || die "the new binary does not run on this server"
[ -f "$BIN" ] && cp -p "$BIN" "$BIN.prev"
mv -f "$BIN.new" "$BIN"
rm -rf "$ROOT/trained.new"
mkdir -p "$ROOT/trained.new"
tar xzf /tmp/optionselling-preview-trained.tgz -C "$ROOT/trained.new"
[ -d "$ROOT/trained.new/trained" ] || die "the models archive has no trained folder"
rm -rf "$ROOT/trained.old"
[ -d "$ROOT/trained" ] && mv "$ROOT/trained" "$ROOT/trained.old"
mv "$ROOT/trained.new/trained" "$ROOT/trained"
rm -rf "$ROOT/trained.new" "$ROOT/trained.old"
say "binary $BIN ($(sha256sum "$BIN" | cut -c1-12)), models $ROOT/trained"

# ---- login and broker token: copies in the preview's own home (no Telegram settings are copied)
PSECRETS="$ROOT/home/.config/optionselling"
LOGIN_ARGS=()
if [ -n "$LIVE_LOGIN_ENV_USER" ] && [ -n "$LIVE_LOGIN_ENV_HASH" ]; then
  say "login: the live desk's login from its environment"
else
  src="${LIVE_LOGIN_FILE:-${LIVE_LOGIN_ENV_FILE:-$LIVE_HOME/.config/optionselling/desk_login.json}}"
  src="${src/#\~/$LIVE_HOME}"
  [ -f "$src" ] || die "no desk login found at $src"
  install -m 600 "$src" "$PSECRETS/desk_login.json"
  LOGIN_ARGS=(--login-file "$PSECRETS/desk_login.json")
  say "login: copy of $src"
fi
broker_from="$LIVE_SECRETS/brokers"
copied=0
for kind in broker groww; do
  f="$broker_from/$LIVE_STEM.$kind.json"
  [ -f "$f" ] || f="$LIVE_DATA_DIR/$LIVE_STEM.$kind.json"     # older desks kept it beside the database
  if [ -f "$f" ]; then install -m 600 "$f" "$PSECRETS/brokers/preview.$kind.json"; copied=$((copied + 1)); fi
done
say "broker settings: $copied file(s) copied from $broker_from (the preview's own copies; the live files are not shared)"
CONFIG_ARGS=()
if [ -n "$LIVE_CONFIG" ]; then
  [ -f "$LIVE_CONFIG" ] || die "the live desk's --config $LIVE_CONFIG is missing"
  install -m 600 "$LIVE_CONFIG" "$ROOT/config.json"
  CONFIG_ARGS=(--config "$ROOT/config.json")
fi
{
  if [ -n "$LIVE_LOGIN_ENV_USER" ] && [ -n "$LIVE_LOGIN_ENV_HASH" ]; then
    echo "OPTIONSELLING_DESK_USER=$LIVE_LOGIN_ENV_USER"
    echo "OPTIONSELLING_DESK_PASSWORD_HASH=$LIVE_LOGIN_ENV_HASH"
  fi
  for kv in "${LIVE_CAPITAL_ENV[@]}"; do echo "$kv"; done
  # the live desk's guarded login holds here too (its logins are saved here, but the preview has no Telegram to tell)
  env_of "$LIVE_SERVICE" | tr ' ' '\n' | grep -x 'OPTIONSELLING_LOGIN_GUARD=1' || true
  # Bank Nifty is an engine of the one desk now: its capital, as the live Bank Nifty desk has it
  echo "OPTIONSELLING_ALGO_CAPITAL_BANKNIFTY=${LIVE_BN_CAPITAL:-250000}"
} >"$ROOT/preview.env"
chmod 600 "$ROOT/preview.env"

# ---- data: copy (first deploy only), recopy, or fresh
backup_db() {  # src dst: a consistent copy, opening the source read only
  if command -v sqlite3 >/dev/null; then
    sqlite3 -readonly "$1" ".backup '$2'"
  elif command -v python3 >/dev/null; then
    python3 -c 'import sqlite3,sys; s=sqlite3.connect("file:"+sys.argv[1]+"?mode=ro",uri=True); d=sqlite3.connect(sys.argv[2]); s.backup(d); d.close(); s.close()' "$1" "$2"
  else
    cp -p "$1" "$2"
  fi
}
have_data=0; ls "$ROOT/data"/*.db >/dev/null 2>&1 && have_data=1
if [ "$PREVIEW_DATA" != copy ] && [ "$have_data" = 1 ]; then
  mkdir -p "$ROOT/data-aside-$STAMP"
  find "$ROOT/data" -mindepth 1 -maxdepth 1 -exec mv {} "$ROOT/data-aside-$STAMP/" \;
  say "the preview's old data put aside in $ROOT/data-aside-$STAMP"
  have_data=0
fi
if [ "$have_data" = 1 ]; then
  say "data: keeping the preview's own data in $ROOT/data"
elif [ "$PREVIEW_DATA" = fresh ]; then
  say "data: starting empty"
else
  n=0
  for f in "$LIVE_DATA_DIR/$LIVE_STEM.db" "$LIVE_DATA_DIR/$LIVE_STEM"_*.db; do
    [ -f "$f" ] || continue
    rest="$(basename "$f")"; rest="${rest#"$LIVE_STEM"}"
    backup_db "$f" "$ROOT/data/preview$rest"
    n=$((n + 1))
  done
  for d in "$LIVE_DATA_DIR"/footprint "$LIVE_DATA_DIR"/footprint_*; do
    [ -d "$d" ] && cp -a "$d" "$ROOT/data/"
  done
  say "data: read-only copy of $n live database(s) into $ROOT/data"
fi
chown -R "$LIVE_USER:$LIVE_GROUP" "$ROOT"
chown -R root:root "$ROOT/bin"   # the desk runs its binary but cannot replace it
chmod 700 "$ROOT/home"

# ---- command lines: the live flags, with the preview's port, data, login and models, and never live orders
build_argv() {  # underlying(""=nifty) port db capital indices
  local und="$1" port="$2" db="$3" cap="$4" idx="$5" skip=0 a out=("$BIN")
  [ ${#CONFIG_ARGS[@]} -gt 0 ] && out+=("${CONFIG_ARGS[@]}")
  [ -n "$und" ] && out+=(--underlying "$und")
  for a in "${LIVE_GLOBALS[@]}"; do
    if [ "$skip" = 1 ]; then skip=0; continue; fi
    case "$a" in
      --config | --underlying) skip=1 ;;
      --config=* | --underlying=*) ;;
      --algo-capital) [ -n "$cap" ] && skip=1 || out+=("$a") ;;
      --algo-capital=*) [ -n "$cap" ] || out+=("$a") ;;
      *) out+=("$a") ;;
    esac
  done
  [ -n "$cap" ] && out+=(--algo-capital "$cap")
  out+=(ui)
  skip=0
  for a in "${LIVE_UI[@]}"; do
    if [ "$skip" = 1 ]; then skip=0; continue; fi
    case "$a" in
      --allow-live-orders | --no-telegram | --no-login) ;;
      --host | --port | --db | --footprint-dir | --telegram-file | --bot-url | --login-file | --indices) skip=1 ;;
      --host=* | --port=* | --db=* | --footprint-dir=* | --telegram-file=* | --bot-url=* | --login-file=* | --indices=*) ;;
      *) out+=("$a") ;;
    esac
  done
  out+=(--host 127.0.0.1 --port "$port" --db "$db" --no-telegram)
  [ ${#LOGIN_ARGS[@]} -gt 0 ] && out+=("${LOGIN_ARGS[@]}")
  [ -n "$idx" ] && out+=(--indices "$idx")
  printf '%s ' "${out[@]}"
}
DESK_EXEC="$(build_argv "" "$PREVIEW_PORT" "$ROOT/data/preview.db" "" "$PREVIEW_INDICES")"
case "$DESK_EXEC" in *--allow-live-orders*) die "a preview command line has --allow-live-orders" ;; esac

write_unit() {  # name description exec underlying
  cat >"/etc/systemd/system/$1.service" <<UNIT
# Written by deploy/preview_server_side.sh: the PREVIEW desk, simulator only. Remove with: deploy_preview.sh <host> remove
[Unit]
Description=$2
After=network-online.target
Wants=network-online.target

[Service]
User=$LIVE_USER
Group=$LIVE_GROUP
WorkingDirectory=$ROOT
Environment=HOME=$ROOT/home
Environment=OPTIONSELLING_SECRETS_DIR=$PSECRETS
Environment=OPTIONSELLING_TELEGRAM_FILE=$PSECRETS/telegram.json
Environment=OPTIONSELLING_TRAINED_DIR=$ROOT/trained
Environment=OPTIONSELLING_BROKER_STEM=preview
Environment=OPTIONSELLING_UNDERLYING=$4
Environment=MALLOC_ARENA_MAX=2
EnvironmentFile=-$ROOT/preview.env
ExecStart=$3
Restart=on-failure
RestartSec=5

[Install]
WantedBy=multi-user.target
UNIT
  rm -rf "/etc/systemd/system/$1.service.d"
}
rm -f "$PSECRETS/telegram.json"
write_unit "$P" "Option Desk PREVIEW (one desk: Nifty, Bank Nifty and the index selector, simulator only)" "$DESK_EXEC" nifty
write_unit "$P-exits" "Option Desk PREVIEW exit guard (Nifty)" "$BIN exit-guard --db $ROOT/data/preview.db" nifty
write_unit "$P-banknifty-exits" "Option Desk PREVIEW exit guard (Bank Nifty)" "$BIN --underlying banknifty exit-guard --db $ROOT/data/preview_banknifty.db" banknifty
say "preview desk: $DESK_EXEC"

systemctl daemon-reload
for u in "${UNITS[@]}"; do systemctl enable --quiet "$u"; systemctl restart "$u"; done

ok=1
for pair in "one:$PREVIEW_PORT:$P"; do
  IFS=: read -r name port unit <<<"$pair"
  code=000
  for _ in $(seq 1 30); do
    code="$(curl -s -o /dev/null -w '%{http_code}' --max-time 5 "http://127.0.0.1:$port/login" || true)"
    [ "$code" = 200 ] && break
    sleep 2
  done
  if [ "$code" = 200 ] && systemctl is-active --quiet "$unit"; then
    say "preview $name desk OK on 127.0.0.1:$port"
    for _ in $(seq 1 15); do pgrep -f -- "--underlying banknifty .*ui .*preview_banknifty.db" >/dev/null && break; sleep 2; done
    pgrep -f -- "--underlying banknifty .*ui .*preview_banknifty.db" >/dev/null && say "Bank Nifty runs inside the preview desk" \
      || { ok=0; say "Bank Nifty did not start inside the preview desk"; }
  else
    ok=0; say "preview $name desk NOT answering on 127.0.0.1:$port (HTTP $code)"
    journalctl -u "$unit" -n 30 --no-pager >&2 || true
  fi
done
if pgrep -af "/opt/optionselling-preview/bin" 2>/dev/null | grep -q -- --allow-live-orders; then
  ok=0; say "a preview process has --allow-live-orders: not expected"
fi
[ "$ok" = 1 ] || die "the preview desk did not come up fully (the live desk was not touched). Logs: journalctl -u $P"

# ---- Caddy: the preview's own site; only if its name points at this server like the live desk's
ip_of() { getent ahostsv4 "$1" 2>/dev/null | awk 'NR == 1 { print $1 }'; }
P_IP="$(ip_of "$PREVIEW_HOST")"; L_IP="$( [ -n "$LIVE_HOST" ] && ip_of "$LIVE_HOST" || true)"
if ! have_caddy; then
  say "WARNING: no Caddy found; the preview runs on 127.0.0.1:$PREVIEW_PORT only (use an ssh tunnel)"
elif [ -z "$P_IP" ] || { [ -n "$L_IP" ] && [ "$P_IP" != "$L_IP" ]; }; then
  say "WARNING: $PREVIEW_HOST does not point at this server (${P_IP:-no address}; live ${L_IP:-?}); Caddy left as it was."
  say "The preview runs on 127.0.0.1:$PREVIEW_PORT: open it with an ssh tunnel, or set PREVIEW_HOST to a name that points here."
else
  NEW="$(mktemp /tmp/Caddyfile.preview.XXXXXX)"
  caddy_strip "$CADDYFILE" >"$NEW"
  cat >>"$NEW" <<CADDY

$BEGIN_MARK
$PREVIEW_HOST {
	reverse_proxy 127.0.0.1:$PREVIEW_PORT
}
$END_MARK
CADDY
  caddy_apply "$NEW"
fi

# ---- the live desk is as it was
[ "$(sha256sum "$LIVE_BIN" | cut -d' ' -f1)" = "$LIVE_SHA_BEFORE" ] || die "the live binary changed during this run: check $LIVE_BIN"
systemctl is-active --quiet "$LIVE_SERVICE" && say "live desk $LIVE_SERVICE still running, binary unchanged" \
  || say "WARNING: the live desk $LIVE_SERVICE is not running (this script did not stop it)"
say "preview: simulator only (no --allow-live-orders), no Telegram, data in $ROOT/data"
say "address: https://$PREVIEW_HOST"
say "SERVER DONE"
