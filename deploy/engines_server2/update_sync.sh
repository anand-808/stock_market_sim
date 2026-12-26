#!/usr/bin/env bash
# From the laptop: the two ends of the settings sync between the servers (what they send: engines_sync.sh, sync_recv.sh).
# The desk, the engines and their data are not touched; only the small sync service on server 1 restarts.
#
#   S1=ubuntu@<server 1> S2=ubuntu@<server 2> SSH_OPTS="-i ~/.ssh/key" bash deploy/engines_server2/update_sync.sh
#
# The old scripts stay beside the new ones as *.bak-<stamp>; the last lines say how to go back.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
[ -n "${S1:-}" ] && [ -n "${S2:-}" ] || { echo "S1=ubuntu@<server 1> S2=ubuntu@<server 2> bash deploy/engines_server2/update_sync.sh" >&2; exit 2; }
STAMP="$(date +%Y%m%d-%H%M%S)"
bash -n "$HERE/engines_sync.sh" && bash -n "$HERE/sync_recv.sh"
put() { # ssh target, script here, where it goes
  # shellcheck disable=SC2086
  scp -q -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-} "$HERE/$2" "$1:/tmp/$2"
  # shellcheck disable=SC2086
  ssh -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-} "$1" "sudo cp -p $3 $3.bak-$STAMP && sudo install -m 755 -o root -g root /tmp/$2 $3 && rm -f /tmp/$2"
}
# the receiving end first: it passes over what it does not know, and so does the old one
put "$S2" sync_recv.sh /usr/local/sbin/engines-sync-recv
put "$S1" engines_sync.sh /usr/local/sbin/engines-sync
# shellcheck disable=SC2086
ssh -o BatchMode=yes ${SSH_OPTS:-} "$S1" "sudo systemctl restart optiondesk-engines-sync; sleep 25; systemctl is-active optiondesk-engines-sync; sudo journalctl -u optiondesk-engines-sync -n 3 --no-pager"
# shellcheck disable=SC2086
ssh -o BatchMode=yes ${SSH_OPTS:-} "$S2" "sudo sh -c '. /usr/local/sbin/engines-common.sh; echo \"last sign of life from server 1:\"; cat \$S2_ROOT/data/shared/server1.json; date +%s'"
echo "-- to go back: on server 2: sudo cp -p /usr/local/sbin/engines-sync-recv.bak-$STAMP /usr/local/sbin/engines-sync-recv"
echo "--             on server 1: sudo cp -p /usr/local/sbin/engines-sync.bak-$STAMP /usr/local/sbin/engines-sync && sudo systemctl restart optiondesk-engines-sync"
echo "SYNC DONE"
