#!/usr/bin/env bash
# Deploy the Rust desk to the Oracle server as one desk: Nifty, with Bank Nifty and the index selector's other
# indices (Sensex, Fin Nifty, Midcap Select) running inside it; one URL, one login, a switch in the page.
#
# Run it from a clone of the repo on the banknifty branch, on any machine that can ssh to the server:
#
#   bash deploy/deploy_oracle.sh ubuntu@<server-ip>            # or: DEPLOY_HOST=ubuntu@<server-ip> bash deploy/deploy_oracle.sh
#
# Arguments / env (all but the host have defaults):
#   $1 or DEPLOY_HOST     ssh target, e.g. ubuntu@1.2.3.4 (an ssh config alias works too)        REQUIRED
#   $2 or DESK_SERVICE    the Nifty desk's systemd service            default optionselling-desk
#         EXITS_SERVICE   the Nifty exit guard's systemd service      default optionselling-exits
#         BN_CAPITAL      Bank Nifty algo capital in rupees           default 250000
#         INDICES         the other indices inside the desk           default sensex,finnifty,midcpnifty
#         LOGIN_GUARD     0 leaves the guarded login off                default 1 (this desk only)
#         SSH_OPTS        extra ssh options, e.g. "-i ~/.ssh/oracle.key"
#         DESK_URL        public URL for the final check             default https://option-desk.duckdns.org
#         ENGINES_HOST    ssh target of server 2, REQUIRED when the index engines run there (deploy/engines_server2):
#                         it gets the same binary and models first, then server 1 is deployed as below
#
# What it does (each step stops the script on failure; the old binary and the database are backed up first):
#   1. picks the prebuilt static binary in deploy/bin for the server's CPU (x86_64 or aarch64) and copies it over
#   2. backs up the database folder and the old binary, installs the new binary
#   3. Nifty desk: keeps its unit and flags exactly as they are (its Groww live switch stays as it was) and only
#      adds MALLOC_ARENA_MAX=2 (memory fix found in the load test) as a drop-in
#   4. one desk: a drop-in on the Nifty unit lists the indices that run inside it (Bank Nifty always), each simulator
#      only with its own database next to the Nifty desk's (Bank Nifty keeps <stem>_banknifty.db, so its history
#      and positions carry on). The separate Bank Nifty desk unit is stopped and removed (saved in the backup
#      folder); the Bank Nifty exit guard optionselling-exits-banknifty stays on the same database
#   5. Caddy: the old cookie route to the Bank Nifty desk is removed (validated, rolled back on error)
#      The new indices' model folders (python/optionselling/trained/<index>) go into the desk's trained folder.
#   6. restarts and checks the desk answers, Bank Nifty runs inside it, and the public URL answers; prints how to roll back
set -euo pipefail

HOST="${1:-${DEPLOY_HOST:-}}"
SERVICE="${2:-${DESK_SERVICE:-optionselling-desk}}"
EXITS="${EXITS_SERVICE:-optionselling-exits}"
INDICES="${INDICES:-sensex,finnifty,midcpnifty}"
BN_CAPITAL="${BN_CAPITAL:-250000}"
DESK_URL="${DESK_URL:-https://option-desk.duckdns.org}"
[ -n "$HOST" ] || { echo "usage: bash deploy/deploy_oracle.sh user@server [desk-service]" >&2; exit 2; }
case "$BN_CAPITAL" in *[!0-9]*) echo "BN_CAPITAL must be a number" >&2; exit 2 ;; esac
case "$INDICES" in *[!a-z0-9,]*) echo "INDICES: index keys separated by commas" >&2; exit 2 ;; esac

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

# engines on server 2 (deploy/engines_server2): both servers must run the same binary
SPLIT=0
"${SSH[@]}" "test -f /etc/systemd/system/$SERVICE.service.d/70-engines-server2.conf" && SPLIT=1
if [ "$SPLIT" = 1 ] && [ -z "${ENGINES_HOST:-}" ]; then
  echo "the index engines run on server 2: set ENGINES_HOST=ubuntu@<server 2> so it gets this binary too (nothing changed)" >&2; exit 1
fi

say "copy binary"
"${SCP[@]}" "$BIN" "$HOST:/tmp/optionselling-rs.new.gz"
"${SCP[@]}" "$HERE/server_side.sh" "$HOST:/tmp/optionselling-deploy-server.sh"
TRAINED_TGZ="$(mktemp "${TMPDIR:-/tmp}/optionselling-trained.XXXXXX")"
trap 'rm -f "$TRAINED_TGZ"' EXIT
tar czf "$TRAINED_TGZ" -C "$HERE/../python/optionselling" trained
"${SCP[@]}" "$TRAINED_TGZ" "$HOST:/tmp/optionselling-trained.tgz"

if [ "$SPLIT" = 1 ]; then
  # shellcheck disable=SC2086
  SSH2=(ssh -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-} "$ENGINES_HOST")
  say "server 2 ($ENGINES_HOST): the engines get the new binary and models first"
  [ "$("${SSH2[@]}" uname -m)" = "$ARCH" ] || { echo "server 2 has another CPU than server 1" >&2; exit 1; }
  "${SCP[@]}" "$BIN" "$TRAINED_TGZ" "$HERE/engines_server2/update_server2.sh" "$ENGINES_HOST:/tmp/"
  "${SSH2[@]}" "mv -f /tmp/$(basename "$BIN") /tmp/optionselling-rs.new.gz && mv -f /tmp/$(basename "$TRAINED_TGZ") /tmp/optionselling-trained.tgz && sudo RETIRE_ANYWAY='${RETIRE_ANYWAY:-0}' bash /tmp/update_server2.sh"
fi

say "install on the server"
"${SSH[@]}" "sudo SERVICE='$SERVICE' EXITS='$EXITS' BN_CAPITAL='$BN_CAPITAL' INDICES='$INDICES' LOGIN_GUARD='${LOGIN_GUARD:-1}' bash /tmp/optionselling-deploy-server.sh"

say "public check"
code="$(curl -s -o /dev/null -w '%{http_code}' --max-time 20 "$DESK_URL/login" || true)"
echo "$DESK_URL/login -> HTTP $code"
# the guarded login needs a location, which a browser refuses to give when this header forbids it
if curl -s --max-time 20 "$DESK_URL/auth/status" | grep -q '"guard": true' &&
  curl -sI --max-time 20 "$DESK_URL/login" | grep -i '^permissions-policy' | grep -q 'geolocation=()'; then
  echo "WARNING: $DESK_URL still sends geolocation=(), so nobody can log in to this desk. Allow it in Caddy, or run this again with LOGIN_GUARD=0" >&2
  exit 1
fi
case "$code" in 200|302|303) echo "DEPLOY OK" ;; *) echo "public URL did not answer 200; the desks are up on the server (see above)"; exit 1 ;; esac
