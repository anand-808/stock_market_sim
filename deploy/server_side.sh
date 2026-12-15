#!/usr/bin/env bash
# The server half of deploy/deploy_oracle.sh (run there as root with SERVICE, EXITS, BN_PORT, BN_CAPITAL set).
# Expects the new binary at /tmp/optionselling-rs.new.gz.
set -euo pipefail
SERVICE="${SERVICE:-optionselling-desk}"
EXITS="${EXITS:-optionselling-exits}"
BN_PORT="${BN_PORT:-8767}"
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
say "Nifty desk: $BIN_PATH, db $DB; Bank Nifty db $BN_DB, port $BN_PORT"

# ---- the new binary
NEW="$BIN_PATH.new"
gunzip -c /tmp/optionselling-rs.new.gz >"$NEW"
chmod 755 "$NEW"
"$NEW" --underlying banknifty --algo-capital "$BN_CAPITAL" --help >/dev/null || die "the new binary does not run on this server"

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

# ---- Nifty: unchanged flags, only the memory setting
for u in "$SERVICE" "$EXITS"; do
  systemctl cat "$u" >/dev/null 2>&1 || continue
  mkdir -p "/etc/systemd/system/$u.service.d"
  printf '[Service]\nEnvironment=MALLOC_ARENA_MAX=2\n' >"/etc/systemd/system/$u.service.d/50-malloc.conf"
done

# ---- Bank Nifty: a copy of each Nifty unit with its own command line
bn_desk_argv() {
  local out=("$BIN_PATH" --underlying banknifty --algo-capital "$BN_CAPITAL") skip=0 a
  for ((i = 1; i < ${#DESK_ARGV[@]}; i++)); do
    a="${DESK_ARGV[$i]}"
    if [ "$skip" = 1 ]; then skip=0; continue; fi
    case "$a" in
      --allow-live-orders | --no-telegram) ;;                  # Bank Nifty: simulator only, no second Telegram bot
      --port) out+=(--port "$BN_PORT"); skip=1 ;;
      --port=*) out+=("--port=$BN_PORT") ;;
      --db) out+=(--db "$BN_DB"); skip=1 ;;
      --db=*) out+=("--db=$BN_DB") ;;
      --footprint-dir | --telegram-file | --bot-url | --underlying | --algo-capital) skip=1 ;;
      --footprint-dir=* | --telegram-file=* | --bot-url=* | --underlying=* | --algo-capital=*) ;;
      *) out+=("$a") ;;
    esac
  done
  out+=(--no-telegram)
  printf '%s ' "${out[@]}"
}
make_bn_unit() {  # nifty-unit bn-unit execstart description
  local src="$1" dst="$2" exec="$3" desc="$4" frag
  frag="$(fragment_of "$src")"
  [ -f "$frag" ] || die "no unit file for $src"
  sed -e "s|^Description=.*|Description=$desc|" "$frag" >"/etc/systemd/system/$dst.service"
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
ExecStart=$exec
UNIT
}
BN_EXEC="$(bn_desk_argv)"
say "Bank Nifty desk: $BN_EXEC"
make_bn_unit "$SERVICE" "$BN_SERVICE" "$BN_EXEC" "Option Desk (Bank Nifty, simulator only)"
if systemctl cat "$EXITS" >/dev/null 2>&1; then
  make_bn_unit "$EXITS" "$BN_EXITS" "$BIN_PATH --underlying banknifty exit-guard --db $BN_DB" "Option Desk exit guard (Bank Nifty)"
fi

# ---- Caddy: cookie desk_index=banknifty goes to the Bank Nifty desk
if [ -f "$CADDYFILE" ] && command -v caddy >/dev/null; then
  if grep -q 'desk_index=banknifty' "$CADDYFILE"; then
    say "Caddy already routes Bank Nifty"
  else
    cp -p "$CADDYFILE" "$CADDYFILE.bak-$STAMP"
    # the matcher at site level, its proxy first in the route block (or before the first reverse_proxy)
    MATCH="	@banknifty header_regexp bn Cookie \`(?:^|;\\\\s*)desk_index=banknifty(?:;|\$)\`"
    PROXY="		reverse_proxy @banknifty 127.0.0.1:$BN_PORT"
    if grep -qE '^[[:space:]]*route[[:space:]]*\{' "$CADDYFILE"; then
      awk -v m="$MATCH" -v r="$PROXY" 'done != 1 && /^[[:space:]]*route[[:space:]]*\{/ { print m; print; print r; done = 1; next } { print }' "$CADDYFILE.bak-$STAMP" >"$CADDYFILE"
    else
      awk -v m="$MATCH" -v r="$PROXY" 'done != 1 && /^[[:space:]]*reverse_proxy[[:space:]]/ { print m; print r; done = 1 } { print }' "$CADDYFILE.bak-$STAMP" >"$CADDYFILE"
    fi
    if ! caddy validate --config "$CADDYFILE" --adapter caddyfile >/tmp/caddy-validate.log 2>&1; then
      cp -p "$CADDYFILE.bak-$STAMP" "$CADDYFILE"
      cat /tmp/caddy-validate.log >&2
      die "the Caddy change did not validate; Caddyfile restored, nothing restarted yet (the new binary is installed, old one at $BIN_PATH.bak-$STAMP)"
    fi
    say "Caddy: Bank Nifty route added (backup $CADDYFILE.bak-$STAMP)"
  fi
else
  say "WARNING: no Caddy found; the Bank Nifty desk runs on 127.0.0.1:$BN_PORT but the switch will not reach it"
fi

# ---- restart and check
systemctl daemon-reload
systemctl restart "$SERVICE"
systemctl cat "$EXITS" >/dev/null 2>&1 && systemctl restart "$EXITS"
systemctl enable --quiet "$BN_SERVICE"
systemctl restart "$BN_SERVICE"
if systemctl cat "$BN_EXITS" >/dev/null 2>&1; then systemctl enable --quiet "$BN_EXITS"; systemctl restart "$BN_EXITS"; fi
systemctl reload caddy 2>/dev/null || systemctl restart caddy 2>/dev/null || true

port_of() { local p=""; for ((i = 1; i < ${#DESK_ARGV[@]}; i++)); do case "${DESK_ARGV[$i]}" in --port) p="${DESK_ARGV[$((i + 1))]}" ;; --port=*) p="${DESK_ARGV[$i]#--port=}" ;; esac; done; echo "${p:-8765}"; }
NIFTY_PORT="$(port_of)"
ok=1
for pair in "Nifty:$NIFTY_PORT:$SERVICE" "BankNifty:$BN_PORT:$BN_SERVICE"; do
  IFS=: read -r name port unit <<<"$pair"
  code=000
  for _ in $(seq 1 30); do
    code="$(curl -s -o /dev/null -w '%{http_code}' --max-time 5 "http://127.0.0.1:$port/login" || true)"
    [ "$code" = 200 ] && break
    sleep 2
  done
  if [ "$code" = 200 ] && systemctl is-active --quiet "$unit"; then
    say "$name desk OK on 127.0.0.1:$port ($(systemctl show "$unit" -p MainPID --value | xargs -I{} ps -o rss= -p {} | awk '{printf "%.0f MB", $1/1024}'))"
  else
    ok=0
    say "$name desk NOT answering on 127.0.0.1:$port (HTTP $code)"
    journalctl -u "$unit" -n 30 --no-pager >&2 || true
  fi
done
if pgrep -af "$BN_SERVICE|--underlying banknifty" | grep -q -- '--allow-live-orders'; then
  ok=0; say "Bank Nifty desk has --allow-live-orders: not expected"
fi
[ "$ok" = 1 ] || die "a desk did not come up. To roll back: sudo install -m 755 $BIN_PATH.bak-$STAMP $BIN_PATH && sudo systemctl restart $SERVICE"
say "Nifty live-order flag unchanged: $(printf '%s\n' "${DESK_ARGV[@]}" | grep -qx -- --allow-live-orders && echo 'ON (as before)' || echo 'off (as before)')"
say "Bank Nifty: simulator only (no --allow-live-orders), algo capital Rs $BN_CAPITAL"
say "SERVER DONE"
