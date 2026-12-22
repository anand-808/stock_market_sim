#!/bin/bash
# Takes every screen: computer and phone, light and dark, and the first-day states. Needs `npm install electron` in $1.
# usage: design/phase4/shoot.sh ELECTRON_DIR OUT_DIR
set -e
here="$(cd "$(dirname "$0")" && pwd)"
python3 "$here/shots.py" "$here/desk.html" "$2" "$1"
for i in 0 1 2; do xvfb-run -a "$1/node_modules/.bin/electron" "$here/shoot.js" --no-sandbox --user-data-dir="$1/profile$i" "$1/jobs$i.json" 2>/dev/null | grep png & done
wait
