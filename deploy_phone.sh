#!/usr/bin/env bash
# Put the phone app (static site) and its read-only broker relay on your free Cloudflare account.
#
#   ./deploy_phone.sh               (first run asks you to choose the site's login)
#   ./deploy_phone.sh --set-login   (change the username or password; logs every phone out)
#
# Safe to re-run: it updates the same site and relay (names are kept in deploy.env, see below).
# The whole site is behind a login (site/functions/_middleware.js): without it, nothing of the
# app is sent, not even its code. Only a salted hash of the password is stored, as a Cloudflare
# secret; 5 wrong tries lock the login for 60 s, doubling on each repeat.
# Secrets stay on this laptop, outside the project folder: the relay key, the deploy settings and
# the setup QR code are in ~/.config/optionselling/deploy/ (or $OPTIONSELLING_SECRETS_DIR/deploy/),
# readable by you only, and the key is also in Cloudflare's encrypted secret store. Your broker tokens are never sent here: you type them
# into the app on the phone, which keeps them on the phone.
set -euo pipefail
cd "$(dirname "$0")"
SET_LOGIN=0
[ "${1:-}" = "--set-login" ] && SET_LOGIN=1

PRIVATE="${OPTIONSELLING_SECRETS_DIR:-$HOME/.config/optionselling}/deploy"
DEPLOY_ENV="$PRIVATE/deploy.env"
RELAY_KEY_FILE="$PRIVATE/relay_key"
SETUP_PNG="$PRIVATE/phone-setup.png"
( umask 077; mkdir -p "$PRIVATE" )
chmod 700 "$PRIVATE" 2>/dev/null || true
# Older versions kept these in the project folder: move them out.
for pair in ".deploy.env:$DEPLOY_ENV" ".relay_key:$RELAY_KEY_FILE" "phone-setup.png:$SETUP_PNG"; do
  old="${pair%%:*}"; new="${pair#*:}"
  if [ -e "$old" ]; then
    [ -e "$new" ] || { cp "$old" "$new"; chmod 600 "$new"; }
    rm -f "$old"
    echo "moved $old out of the project to $new"
  fi
done

# Write or replace NAME=VALUE in deploy.env.
remember() {
  grep -v "^$1=" "$DEPLOY_ENV" > "$DEPLOY_ENV.tmp" || true
  echo "$1=$2" >> "$DEPLOY_ENV.tmp"
  mv "$DEPLOY_ENV.tmp" "$DEPLOY_ENV"
  chmod 600 "$DEPLOY_ENV"
}

WR="$PWD/relay/node_modules/.bin/wrangler"
if [ ! -x "$WR" ]; then
  echo "Installing the Cloudflare tool (wrangler)…"
  (cd relay && npm install --no-audit --no-fund)
fi

echo "== 1/6  Cloudflare login (a browser window opens the first time)"
"$WR" whoami >/dev/null 2>&1 || "$WR" login

# Site name: random suffix so the *.pages.dev address is free and hard to guess.
( umask 077; touch "$DEPLOY_ENV" )
# shellcheck disable=SC1090
source "$DEPLOY_ENV"
if [ -z "${SITE_NAME:-}" ]; then
  SITE_NAME="option-desk-$(python3 -c 'import secrets; print(secrets.token_hex(3))')"
  remember SITE_NAME "$SITE_NAME"
fi
SITE_URL="https://$SITE_NAME.pages.dev"

# Relay key: 25 characters in 5 groups, easy to type on a phone if ever needed (~124 bits).
if [ ! -s "$RELAY_KEY_FILE" ]; then
  ( umask 077; python3 -c '
import secrets
a = "abcdefghjkmnpqrstuvwxyz23456789"
print("-".join("".join(secrets.choice(a) for _ in range(5)) for _ in range(5)))' > "$RELAY_KEY_FILE" )
fi
KEY="$(cat "$RELAY_KEY_FILE")"

echo
echo "== 2/6  Deploying the relay (allowed site: $SITE_URL)"
echo "   If Cloudflare asks you to choose a workers.dev subdomain, pick any name."
(cd relay && "$WR" deploy --var "ALLOWED_ORIGIN:$SITE_URL")
if [ -z "${RELAY_URL:-}" ]; then
  echo
  read -rp "Paste the relay address printed above (https://option-desk-relay.….workers.dev): " RELAY_URL
  RELAY_URL="${RELAY_URL%/}"
  case "$RELAY_URL" in
    https://*.workers.dev) remember RELAY_URL "$RELAY_URL" ;;
    *) echo "That does not look like a workers.dev address. Run the script again." >&2; exit 1 ;;
  esac
fi

echo
echo "== 3/6  Storing the relay key as a Cloudflare secret"
printf '%s' "$KEY" | (cd relay && "$WR" secret put RELAY_KEY)

echo
echo "== 4/6  The site's login"
"$WR" pages project create "$SITE_NAME" --production-branch main >/dev/null 2>&1 || true
if [ "${LOGIN_SET:-}" != "1" ] || [ "$SET_LOGIN" = "1" ]; then
  echo "   Choose the login for the phone app. Anyone without it sees only a login page."
  read -rp "   Username [desk]: " LOGIN_USER
  LOGIN_USER="${LOGIN_USER:-desk}"
  while true; do
    read -rsp "   Password (at least 10 characters): " PW1; echo
    read -rsp "   Same password again: " PW2; echo
    if [ "$PW1" != "$PW2" ]; then echo "   They differ. Try again."; continue; fi
    if [ "${#PW1}" -lt 10 ]; then echo "   Too short. Try again."; continue; fi
    break
  done
  LOGIN_JSON="$(printf '%s' "$PW1" | python3 tools/make_site_login.py "$LOGIN_USER")"
  unset PW1 PW2
  printf '%s' "$LOGIN_JSON" | "$WR" pages secret put DESK_LOGIN --project-name "$SITE_NAME" >/dev/null
  unset LOGIN_JSON
  # A new session secret with every new login: phones logged in before must log in again.
  python3 -c 'import secrets; print(secrets.token_urlsafe(32), end="")' \
    | "$WR" pages secret put SESSION_SECRET --project-name "$SITE_NAME" >/dev/null
  remember LOGIN_SET 1
  remember LOGIN_USER "$LOGIN_USER"
  echo "   Login saved (username: $LOGIN_USER)."
else
  echo "   Login already set (username: ${LOGIN_USER:-desk}). To change it: ./deploy_phone.sh --set-login"
fi
# The lockout counter lives in a small KV store (free).
if [ -z "${LOGIN_KV_ID:-}" ]; then
  "$WR" kv namespace create desk-login >/dev/null 2>&1 || true
  LOGIN_KV_ID="$("$WR" kv namespace list 2>/dev/null | python3 -c '
import json, sys
text, items = sys.stdin.read(), []
for i, ch in enumerate(text):  # the JSON list, skipping any "[WARNING]" lines before it
    if ch == "[":
        try:
            items = json.JSONDecoder().raw_decode(text[i:])[0]
            if isinstance(items, list):
                break
        except ValueError:
            pass
print(next((n["id"] for n in items if isinstance(n, dict) and str(n.get("title", "")).endswith("desk-login")), ""))' || true)"
  if [ -z "$LOGIN_KV_ID" ]; then
    echo "Could not create the login lockout store (KV). Run the script again." >&2
    exit 1
  fi
  remember LOGIN_KV_ID "$LOGIN_KV_ID"
fi
cat > site/wrangler.toml <<TOML
# Written by deploy_phone.sh: the Pages project, its build folder and the lockout store.
name = "$SITE_NAME"
pages_build_output_dir = "../web"
compatibility_date = "2025-06-01"

[[kv_namespaces]]
binding = "LOGIN_KV"
id = "$LOGIN_KV_ID"
TOML

echo
echo "== 5/6  Building and publishing the site"
python3 tools/build_web.py --relay-url "$RELAY_URL"
(cd site && "$WR" pages deploy --project-name "$SITE_NAME" --branch main --commit-dirty=true)

echo
echo "== 6/6  Phone setup QR code"
SETUP="$SITE_URL/#key=$KEY"
node -e '
const QR = require("./relay/node_modules/qrcode");
QR.toFile(process.argv[2], process.argv[1], { width: 600, margin: 4 }, (e) => { if (e) { console.error(e); process.exit(1); } });
' "$SETUP" "$SETUP_PNG"
chmod 600 "$SETUP_PNG"
command -v xdg-open >/dev/null && xdg-open "$SETUP_PNG" >/dev/null 2>&1 || true

cat <<EOF

Done.
  Site:   $SITE_URL
  Relay:  $RELAY_URL
  Key:    $KEY        (also in $RELAY_KEY_FILE)

On your iPhone:
  1. Scan $SETUP_PNG (opened on screen) with the Camera app and tap the banner.
     Log in with the username and password you chose. The app then opens and remembers the
     relay key; the key is then removed from the address. A login lasts 30 days per device.
  2. Wait for it to load once (about 15 MB), then Share -> Add to Home Screen.
     The Home Screen app keeps its own login: log in there once more.
  3. Open it from the home-screen icon. If the button at the bottom says "Relay: off",
     tap it and type the key above (the address is already filled in).
  4. Live market tab -> paste today's INDstocks token -> Save & Connect.

The QR code contains your relay key: do not share it. Delete $SETUP_PNG after setup.
EOF
