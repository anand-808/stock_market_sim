#!/usr/bin/env bash
# Deploy a PREVIEW copy of the desk to the Oracle server, next to the live desk and without touching it.
#
# Run it from a clone of the repo on the branch you want to preview (preview/all-done), on any machine that can
# ssh to the server (the same one you use for deploy/deploy_oracle.sh):
#
#   bash deploy/deploy_preview.sh ubuntu@<server-ip>
#   bash deploy/deploy_preview.sh ubuntu@<server-ip> remove        # stop the preview and take it off Caddy
#
# The preview is a separate desk, simulator only:
#   * its own binary file      /opt/optionselling-preview/bin/optionselling-rs   (the live binary is not replaced)
#   * its own systemd units    optionselling-preview, optionselling-preview-exits,
#                              optionselling-preview-banknifty, optionselling-preview-banknifty-exits
#   * its own ports            8771 (Nifty, with the index selector's other indices behind it) and 8772 (Bank Nifty)
#   * its own data folder      /opt/optionselling-preview/data   (preview.db, preview_banknifty.db, ...)
#                              On the first deploy it starts from a read-only copy of the live databases, so the
#                              pages have your history to show; later deploys keep the preview's own data.
#   * its own home folder      /opt/optionselling-preview/home   (a copy of your desk login and broker token, no
#                              Telegram settings: the preview sends no Telegram messages)
#   * its own models           /opt/optionselling-preview/trained (this checkout's python/optionselling/trained)
#   * never --allow-live-orders: nothing is sent to a broker's order endpoints
#   * its own address          https://preview.<your desk's domain>, a separate site block in Caddy, marked so it
#                              can be found and removed; the Caddyfile is validated and restored if it fails
#
# Arguments / env (all but the host have defaults):
#   $1 or DEPLOY_HOST      ssh target, e.g. ubuntu@1.2.3.4 (an ssh config alias works too)        REQUIRED
#   $2                     "remove" to take the preview down (its data folder is kept)
#   DESK_SERVICE           the LIVE Nifty desk's unit, read only (to find its user, login, broker files, flags)
#                                                                    default optionselling-desk
#   PREVIEW_PORT           default 8771
#   PREVIEW_BN_PORT        default 8772
#   PREVIEW_INDICES        the index selector's extra indices        default sensex,finnifty,midcpnifty,niftynxt50
#   PREVIEW_DATA           copy (default: copy live data on the first deploy, keep the preview's after that),
#                          recopy (put the preview's data aside and copy the live data again), fresh (start empty)
#   DESK_URL               the live desk's public URL                default https://option-desk.duckdns.org
#   PREVIEW_HOST           the preview's host name                   default preview.<host of DESK_URL>
#   SSH_OPTS               extra ssh options, e.g. "-i ~/.ssh/oracle.key"
set -euo pipefail

HOST="${1:-${DEPLOY_HOST:-}}"
ACTION="${2:-deploy}"
LIVE_SERVICE="${DESK_SERVICE:-optionselling-desk}"
PREVIEW_PORT="${PREVIEW_PORT:-8771}"
PREVIEW_BN_PORT="${PREVIEW_BN_PORT:-8772}"
PREVIEW_INDICES="${PREVIEW_INDICES:-sensex,finnifty,midcpnifty,niftynxt50}"
PREVIEW_DATA="${PREVIEW_DATA:-copy}"
DESK_URL="${DESK_URL:-https://option-desk.duckdns.org}"
LIVE_HOST="${DESK_URL#*://}"; LIVE_HOST="${LIVE_HOST%%/*}"; LIVE_HOST="${LIVE_HOST%%:*}"
PREVIEW_HOST="${PREVIEW_HOST:-preview.$LIVE_HOST}"

[ -n "$HOST" ] || { echo "usage: bash deploy/deploy_preview.sh user@server [remove]" >&2; exit 2; }
case "$ACTION" in deploy | remove) ;; *) echo "second argument: 'remove' or nothing" >&2; exit 2 ;; esac
case "$PREVIEW_PORT$PREVIEW_BN_PORT" in *[!0-9]*) echo "PREVIEW_PORT and PREVIEW_BN_PORT must be numbers" >&2; exit 2 ;; esac
[ "$PREVIEW_PORT" != "$PREVIEW_BN_PORT" ] || { echo "PREVIEW_PORT and PREVIEW_BN_PORT must differ" >&2; exit 2; }
case "$PREVIEW_DATA" in copy | recopy | fresh) ;; *) echo "PREVIEW_DATA: copy, recopy or fresh" >&2; exit 2 ;; esac
case "$PREVIEW_INDICES" in *[!a-z0-9,]*) echo "PREVIEW_INDICES: index keys separated by commas" >&2; exit 2 ;; esac
case "$PREVIEW_HOST$LIVE_SERVICE" in *[!A-Za-z0-9.@_-]*) echo "PREVIEW_HOST / DESK_SERVICE: unexpected characters" >&2; exit 2 ;; esac
[ "$PREVIEW_HOST" != "$LIVE_HOST" ] || { echo "PREVIEW_HOST must differ from the live desk's host" >&2; exit 2; }

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
# shellcheck disable=SC2086
SSH=(ssh -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-} "$HOST")
# shellcheck disable=SC2086
SCP=(scp -q -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-})
say() { printf '\n== %s\n' "$*"; }

ENVS="ACTION='$ACTION' LIVE_SERVICE='$LIVE_SERVICE' PREVIEW_PORT='$PREVIEW_PORT' PREVIEW_BN_PORT='$PREVIEW_BN_PORT'"
ENVS="$ENVS PREVIEW_INDICES='$PREVIEW_INDICES' PREVIEW_DATA='$PREVIEW_DATA' PREVIEW_HOST='$PREVIEW_HOST' LIVE_HOST='$LIVE_HOST'"

if [ "$ACTION" = remove ]; then
  say "remove the preview"
  "${SCP[@]}" "$HERE/preview_server_side.sh" "$HOST:/tmp/optionselling-preview-server.sh"
  "${SSH[@]}" "sudo $ENVS bash /tmp/optionselling-preview-server.sh"
  exit 0
fi

say "server CPU"
ARCH="$("${SSH[@]}" uname -m)"
case "$ARCH" in
  x86_64|amd64) BIN="$HERE/bin/optionselling-rs-x86_64.gz" ;;
  aarch64|arm64) BIN="$HERE/bin/optionselling-rs-aarch64.gz" ;;
  *) echo "unsupported server CPU: $ARCH" >&2; exit 1 ;;
esac
[ -s "$BIN" ] || { echo "missing $BIN (git pull the preview branch)" >&2; exit 1; }
if [ -f "$BIN.sha256" ]; then
  want="$(cut -d' ' -f1 "$BIN.sha256")"
  got="$( (sha256sum "$BIN" 2>/dev/null || shasum -a 256 "$BIN") | cut -d' ' -f1)"
  [ "$want" = "$got" ] || { echo "checksum mismatch on $BIN" >&2; exit 1; }
fi
echo "$ARCH -> $(basename "$BIN") ($(git -C "$REPO" rev-parse --abbrev-ref HEAD 2>/dev/null || echo '?') $(git -C "$REPO" rev-parse --short HEAD 2>/dev/null || true))"

say "models"
TRAINED_TGZ="$(mktemp "${TMPDIR:-/tmp}/optionselling-preview-trained.XXXXXX")"
trap 'rm -f "$TRAINED_TGZ"' EXIT
tar czf "$TRAINED_TGZ" -C "$REPO/python/optionselling" trained
echo "python/optionselling/trained -> $(wc -c <"$TRAINED_TGZ" | tr -d ' ') bytes"

say "copy to the server"
"${SCP[@]}" "$BIN" "$HOST:/tmp/optionselling-preview.new.gz"
"${SCP[@]}" "$TRAINED_TGZ" "$HOST:/tmp/optionselling-preview-trained.tgz"
"${SCP[@]}" "$HERE/preview_server_side.sh" "$HOST:/tmp/optionselling-preview-server.sh"

say "install the preview on the server"
"${SSH[@]}" "sudo $ENVS bash /tmp/optionselling-preview-server.sh"

say "public check"
code=000
for _ in $(seq 1 12); do   # a new site's certificate can take a minute
  code="$(curl -s -o /dev/null -w '%{http_code}' --max-time 15 "https://$PREVIEW_HOST/login" || true)"
  case "$code" in 200|302|303) break ;; esac
  sleep 10
done
echo "https://$PREVIEW_HOST/login -> HTTP $code"
case "$code" in
  200|302|303) echo "PREVIEW OK: open https://$PREVIEW_HOST and sign in with your usual desk login" ;;
  *) echo "the preview runs on the server (see above) but https://$PREVIEW_HOST did not answer yet."
     echo "To open it without Caddy:  ssh ${SSH_OPTS:-} -L $PREVIEW_PORT:127.0.0.1:$PREVIEW_PORT $HOST   then http://127.0.0.1:$PREVIEW_PORT"
     exit 1 ;;
esac
