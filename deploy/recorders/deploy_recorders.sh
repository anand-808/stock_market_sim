#!/usr/bin/env bash
# From the laptop: puts the recorders and the prediction log on the servers. The desk and the engines keep running as
# they are: nothing of theirs is replaced or restarted.
#
#   S1=ubuntu@<server 1> S2=ubuntu@<server 2> SSH_OPTS="-i ~/.ssh/key" bash deploy/recorders/deploy_recorders.sh
#
# Which job runs where: recorders.conf. Only one of the servers: leave the other's variable out. Undo on a server:
#   sudo recorders off
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/recorders.conf"
[ -n "${S1:-}${S2:-}" ] || { echo "S1=ubuntu@<server 1> S2=ubuntu@<server 2> bash deploy/recorders/deploy_recorders.sh" >&2; exit 2; }
# the desk's and the engines' processes: the same before and after, or something restarted them
RUNNING="for u in \$(systemctl list-units --type=service --state=running --plain --no-legend 'optionselling-*' 'optiondesk-e*' | cut -d' ' -f1); do echo \"\$u \$(systemctl show \$u -p MainPID --value)\"; done"
one() { # ssh target, jobs
  local host="$1" jobs="$2" arch bin
  # shellcheck disable=SC2086
  local SSH=(ssh -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-} "$host")
  printf '\n== %s: %s\n' "$host" "$jobs"
  arch="$("${SSH[@]}" uname -m)"
  case "$arch" in x86_64 | amd64) arch=x86_64 ;; aarch64 | arm64) arch=aarch64 ;; *) echo "unsupported CPU: $arch" >&2; exit 1 ;; esac
  bin="$HERE/../bin/optionselling-rs-$arch.gz"
  [ "$(cut -d' ' -f1 "$bin.sha256")" = "$( (sha256sum "$bin" 2>/dev/null || shasum -a 256 "$bin") | cut -d' ' -f1)" ] || { echo "checksum mismatch on $bin" >&2; exit 1; }
  # shellcheck disable=SC2086
  scp -q -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-} "$bin" "$host:/tmp/optionselling-recorder.gz"
  # shellcheck disable=SC2086
  scp -q -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-} "$HERE/install_recorders.sh" "$host:/tmp/install_recorders.sh"
  local before after
  before="$("${SSH[@]}" "$RUNNING")"
  "${SSH[@]}" "free -m | sed -n 1,2p; df -h / | tail -n1; sudo bash /tmp/install_recorders.sh $jobs"
  after="$("${SSH[@]}" "$RUNNING")"
  if [ "$before" = "$after" ]; then
    printf -- '-- untouched, still running as before:\n%s\n' "$before"
  else
    printf 'WARNING: a desk process changed during the install\nbefore:\n%s\nafter:\n%s\n' "$before" "$after" >&2
  fi
  "${SSH[@]}" "sudo recorders check; sudo recorders status" || true
}
[ -z "${S2:-}" ] || one "$S2" "${SERVER2_JOBS:-none}"
[ -z "${S1:-}" ] || one "$S1" "${SERVER1_JOBS:-none}"
cat <<'NEXT'

Once, in the evening:
  a year of option flow, so that the IV rank works from the first day (on the server that runs flow, about 10 minutes):
    sudo recorders flow --backfill 252
  the models' past year in the prediction log (each server, each index it has):
    sudo recorders nifty predictions --backfill 250
  then the first check of the models, without waiting for Saturday (each server):
    sudo recorders benchmarks
NEXT
