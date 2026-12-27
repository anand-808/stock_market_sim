#!/usr/bin/env bash
# From the laptop: puts the daily backup on both servers. The desk and the engines keep running as they are; the Backups
# card shows after the desk's next restart (deploy_oracle.sh with this release).
#
#   S1=ubuntu@<server 1> S2=ubuntu@<server 2> SSH_OPTS="-i ~/.ssh/key" bash deploy/backup/deploy_backup.sh
#
# Undo: on each server  sudo bash /usr/local/lib/optiondesk-backup/install_backup.sh off
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
[ -n "${S1:-}" ] || { echo "S1=ubuntu@<server 1> S2=ubuntu@<server 2> bash deploy/backup/deploy_backup.sh" >&2; exit 2; }
STAMP="$(date +%Y%m%d-%H%M%S)"
bash -n "$HERE/install_backup.sh"
bash -n "$HERE/../engines_server2/sync_recv.sh"
RUNNING="for u in \$(systemctl list-units --type=service --state=running --plain --no-legend 'optionselling-*' 'optiondesk-e*' | cut -d' ' -f1); do echo \"\$u \$(systemctl show \$u -p MainPID --value)\"; done"
# shellcheck disable=SC2086
on() { local h="$1"; shift; ssh -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-} "$h" "$@"; }
# shellcheck disable=SC2086
put() { scp -q -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-} "$1" "$2:$3"; }
one() { # ssh target, which server
  local host="$1" n="$2" arch bin before after
  printf '\n== server %s (%s)\n' "$n" "$host"
  arch="$(on "$host" uname -m)"
  case "$arch" in x86_64 | amd64) arch=x86_64 ;; aarch64 | arm64) arch=aarch64 ;; *) echo "unsupported CPU: $arch" >&2; exit 1 ;; esac
  bin="$HERE/../bin/optionselling-rs-$arch.gz"
  [ "$(cut -d' ' -f1 "$bin.sha256")" = "$( (sha256sum "$bin" 2>/dev/null || shasum -a 256 "$bin") | cut -d' ' -f1)" ] || { echo "checksum mismatch on $bin" >&2; exit 1; }
  put "$bin" "$host" /tmp/optiondesk-backup.gz
  put "$HERE/install_backup.sh" "$host" /tmp/install_backup.sh
  before="$(on "$host" "$RUNNING")"
  if [ "$n" = 2 ]; then
    # server 1's key may run this one script on server 2; it now also passes on what the backup asks
    put "$HERE/../engines_server2/sync_recv.sh" "$host" /tmp/sync_recv.sh
    on "$host" "sudo cp -p /usr/local/sbin/engines-sync-recv /usr/local/sbin/engines-sync-recv.bak-$STAMP && sudo install -m 755 -o root -g root /tmp/sync_recv.sh /usr/local/sbin/engines-sync-recv && rm -f /tmp/sync_recv.sh"
  fi
  on "$host" "sudo bash /tmp/install_backup.sh $n && sudo install -m 755 /tmp/install_backup.sh /usr/local/lib/optiondesk-backup/install_backup.sh && rm -f /tmp/install_backup.sh"
  after="$(on "$host" "$RUNNING")"
  if [ "$before" = "$after" ]; then
    printf -- '-- untouched, still running as before:\n%s\n' "$before"
  else
    printf 'WARNING: a desk process changed during the install\nbefore:\n%s\nafter:\n%s\n' "$before" "$after" >&2
  fi
}
# server 2 first: server 1 asks it when it is done
[ -z "${S2:-}" ] || one "$S2" 2
one "$S1" 1
cat <<NEXT

To undo: on each server  sudo bash /usr/local/lib/optiondesk-backup/install_backup.sh off
         on server 2     sudo cp -p /usr/local/sbin/engines-sync-recv.bak-$STAMP /usr/local/sbin/engines-sync-recv
BACKUP DEPLOYED
NEXT
