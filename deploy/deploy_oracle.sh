#!/usr/bin/env bash
# Deploy the banknifty branch's Rust desk to the Oracle server: Nifty and Bank Nifty, one URL, a switch in the page.
#
# Run it from a clone of the repo on the banknifty branch, on any machine that can ssh to the server:
#
#   bash deploy/deploy_oracle.sh ubuntu@<server-ip>            # or: DEPLOY_HOST=ubuntu@<server-ip> bash deploy/deploy_oracle.sh
#
# Arguments / env (all but the host have defaults):
#   $1 or DEPLOY_HOST     ssh target, e.g. ubuntu@1.2.3.4 (an ssh config alias works too)        REQUIRED
#   $2 or DESK_SERVICE    the Nifty desk's systemd service            default optionselling-desk
#         EXITS_SERVICE   the Nifty exit guard's systemd service      default optionselling-exits
#         BN_PORT         port for the Bank Nifty desk                default 8767
#         BN_CAPITAL      Bank Nifty algo capital in rupees           default 250000
#         SSH_OPTS        extra ssh options, e.g. "-i ~/.ssh/oracle.key"
#         DESK_URL        public URL for the final check             default https://option-desk.duckdns.org
#
# What it does (each step stops the script on failure; the old binary and the database are backed up first):
#   1. picks the prebuilt static binary in deploy/bin for the server's CPU (x86_64 or aarch64) and copies it over
#   2. backs up the database folder and the old binary, installs the new binary
#   3. Nifty desk: keeps its unit and flags exactly as they are (its Groww live switch stays as it was) and only
#      adds MALLOC_ARENA_MAX=2 (memory fix found in the load test) as a drop-in
#   4. Bank Nifty desk: new units optionselling-desk-banknifty and optionselling-exits-banknifty, built from the
#      Nifty unit's own command line with --underlying banknifty, its own port, its own database and capital,
#      and WITHOUT --allow-live-orders: it is simulator only until you add that flag yourself
#   5. Caddy: one extra route, cookie desk_index=banknifty -> the Bank Nifty port (validated, rolled back on error)
#   6. restarts and checks both desks answer /data/underlying (locally on the server) and the public URL answers
set -euo pipefail

HOST="${1:-${DEPLOY_HOST:-}}"
SERVICE="${2:-${DESK_SERVICE:-optionselling-desk}}"
EXITS="${EXITS_SERVICE:-optionselling-exits}"
BN_PORT="${BN_PORT:-8767}"
BN_CAPITAL="${BN_CAPITAL:-250000}"
DESK_URL="${DESK_URL:-https://option-desk.duckdns.org}"
[ -n "$HOST" ] || { echo "usage: bash deploy/deploy_oracle.sh user@server [desk-service]" >&2; exit 2; }
case "$BN_PORT$BN_CAPITAL" in *[!0-9]*) echo "BN_PORT and BN_CAPITAL must be numbers" >&2; exit 2 ;; esac

HERE="$(cd "$(dirname "$0")" && pwd)"
# shellcheck disable=SC2086
SSH=(ssh -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-} "$HOST")
# shellcheck disable=SC2086
SCP=(scp -q -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-})

say() { printf '\n== %s\n' "$*"; }

say "server CPU"
ARCH="$("${SSH[@]}" uname -m)"
case "$ARCH" in
  x86_64|amd64) BIN="$HERE/bin/optionselling-rs-x86_64.gz" ;;
  aarch64|arm64) BIN="$HERE/bin/optionselling-rs-aarch64.gz" ;;
  *) echo "unsupported server CPU: $ARCH" >&2; exit 1 ;;
esac
[ -s "$BIN" ] || { echo "missing $BIN (git pull the banknifty branch)" >&2; exit 1; }
if [ -f "$BIN.sha256" ]; then
  want="$(cut -d' ' -f1 "$BIN.sha256")"
  got="$( (sha256sum "$BIN" 2>/dev/null || shasum -a 256 "$BIN") | cut -d' ' -f1)"
  [ "$want" = "$got" ] || { echo "checksum mismatch on $BIN" >&2; exit 1; }
fi
echo "$ARCH -> $(basename "$BIN")"

say "copy binary"
"${SCP[@]}" "$BIN" "$HOST:/tmp/optionselling-rs.new.gz"
"${SCP[@]}" "$HERE/server_side.sh" "$HOST:/tmp/optionselling-deploy-server.sh"

say "install on the server"
"${SSH[@]}" "sudo SERVICE='$SERVICE' EXITS='$EXITS' BN_PORT='$BN_PORT' BN_CAPITAL='$BN_CAPITAL' bash /tmp/optionselling-deploy-server.sh"

say "public check"
code="$(curl -s -o /dev/null -w '%{http_code}' --max-time 20 "$DESK_URL/login" || true)"
echo "$DESK_URL/login -> HTTP $code"
case "$code" in 200|302|303) echo "DEPLOY OK" ;; *) echo "public URL did not answer 200; the desks are up on the server (see above)"; exit 1 ;; esac
