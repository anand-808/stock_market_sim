#!/usr/bin/env bash
# From the laptop: brings the whole desk back on two new, empty Ubuntu servers out of one backup zip. It never touches a
# server that already has a desk. The recovery key is asked once, here, and goes to the two servers over ssh only.
#
# Put the daily zip and every OptionDesk-recordings-*.zip from the Drive folder into one folder first.
#
#   ZIP=~/Downloads/desk/OptionDesk-2027-01-05-2100.zip S1=ubuntu@<new server 1> S2=ubuntu@<new server 2> \
#     SSH_OPTS="-i ~/.ssh/key" bash deploy/backup/new_servers.sh
#
# Both servers must reach each other over their private network, and Oracle's security list must let in ports 80 and 443 on
# server 1, and 8770-8779 from server 1 on server 2. After it: point the web address at the new server 1.
# Recordings that are lost for good: WITHOUT_RECORDINGS=1 goes on without them.
# With one server: leave S2 out only when the zip was made on one server.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
[ -n "${S1:-}" ] && [ -s "${ZIP:-}" ] || { sed -n '2,14p' "$0"; exit 2; }
# shellcheck disable=SC2086
on() { local h="$1"; shift; ssh -o ConnectTimeout=15 ${SSH_OPTS:-} "$h" "$@"; }
# shellcheck disable=SC2086
put() { scp -q -o ConnectTimeout=15 ${SSH_OPTS:-} "$1" "$2:$3"; }
say() { printf '\n== %s\n' "$*"; }
private() { on "$1" "hostname -I" </dev/null | awk '{print $1}'; }
printf 'Recovery key: ' >&2; read -rs KEY; echo >&2
A1="$(private "$S1")"; A2=""
[ -z "${S2:-}" ] || A2="$(private "$S2")"
prepare() { # ssh target, which server, its folder
  local h="$1" n="$2" root="$3" arch
  on "$h" "test ! -e $root/data" </dev/null || { echo "STOPPED: $h already holds a desk in $root" >&2; exit 1; }
  arch="$(on "$h" uname -m </dev/null)"; case "$arch" in arm64) arch=aarch64 ;; amd64) arch=x86_64 ;; esac
  put "$HERE/../bin/optionselling-rs-$arch.gz" "$h" /tmp/optiondesk-backup.gz
  put "$HERE/install_backup.sh" "$h" /tmp/install_backup.sh
  put "$ZIP" "$h" /tmp/desk.zip
  on "$h" "rm -rf /tmp/desk-recordings; mkdir -m 700 /tmp/desk-recordings" </dev/null
  for f in "$(dirname "$ZIP")"/OptionDesk-recordings-*.zip; do if [ -f "$f" ]; then put "$f" "$h" /tmp/desk-recordings/; fi; done
  on "$h" "sudo bash -s" <<SETUP
set -euo pipefail
id desk >/dev/null 2>&1 || useradd --system --home-dir $root --shell /usr/sbin/nologin desk
if [ $n = 1 ]; then command -v caddy >/dev/null || { apt-get update -q >/dev/null && DEBIAN_FRONTEND=noninteractive apt-get install -yq caddy >/dev/null; }; fi
install -d -o desk -g desk $root
install -d -m 700 /etc/optiondesk-backup /etc/optiondesk-backup/secrets /var/lib/optiondesk-backup
install -d /usr/local/lib/optiondesk-backup
gunzip -c /tmp/optiondesk-backup.gz >/usr/local/lib/optiondesk-backup/optiondesk-backup
chmod 755 /usr/local/lib/optiondesk-backup/optiondesk-backup
printf '{"server":$n,"root":"$root","user":"desk","secrets":"/etc/optiondesk-backup/secrets","work":"/var/lib/optiondesk-backup","public":"/var/lib/optiondesk"}' >/etc/optiondesk-backup/config.json
chmod 600 /etc/optiondesk-backup/config.json
SETUP
}
fill() { # ssh target, which server
  printf '%s\n' "$KEY" | on "$1" "sudo /usr/local/lib/optiondesk-backup/optiondesk-backup backup new-server /tmp/desk.zip $2 1=$A1 ${A2:+2=$A2} --recordings /tmp/desk-recordings ${WITHOUT_RECORDINGS:+--without-recordings} && rm -rf /tmp/desk.zip /tmp/desk-recordings"
  on "$1" "if [ -s /etc/iptables/rules.v4 ] && command -v iptables-restore >/dev/null; then sudo iptables-restore --test /etc/iptables/rules.v4 && sudo iptables-restore /etc/iptables/rules.v4; fi"
}
if [ -n "$A2" ]; then
  say "server 2: the engines' half"
  prepare "$S2" 2 "${S2_ROOT:-/opt/engines}"
fi
say "server 1: the desk's half"
prepare "$S1" 1 "${S1_ROOT:-/opt/optionselling}"
[ -z "$A2" ] || { say "server 2: unpacking"; fill "$S2" 2; }
say "server 1: unpacking"
fill "$S1" 1
if [ -n "$A2" ]; then
  say "the key between the two servers"
  pub="$(on "$S1" "sudo cat /root/.ssh/engines_sync.pub")"
  on "$S2" "sudo bash -s" <<KEYS
set -euo pipefail
f=/home/ubuntu/.ssh/authorized_keys
touch \$f; grep -v engines-sync-recv \$f >\$f.new || true
printf 'command="sudo -n /usr/local/sbin/engines-sync-recv \\\\"\$SSH_ORIGINAL_COMMAND\\\\"",from="%s",restrict %s\n' "$A1" "$pub" >>\$f.new
chown ubuntu:ubuntu \$f.new; chmod 600 \$f.new; mv -f \$f.new \$f
KEYS
  # server 2's own identity, read over the connection this laptop already trusts
  id2="$(on "$S2" "cut -d' ' -f1,2 /etc/ssh/ssh_host_ed25519_key.pub")"
  printf '%s %s\n' "$A2" "$id2" | on "$S1" "sudo tee /root/.ssh/engines_known_hosts >/dev/null"
fi
say "start"
start() { on "$1" "sudo bash /tmp/install_backup.sh $2 && sudo systemctl start \$(cd /etc/systemd/system && ls optionselling-*.service optiondesk-engine-*.service optiondesk-exits-*.service optiondesk-engines-sync.service optiondesk-*.timer 2>/dev/null | tr '\n' ' ')"; }
[ -z "$A2" ] || start "$S2" 2
start "$S1" 1
on "$S1" "sudo systemctl restart caddy 2>/dev/null || true"
cat <<NEXT

THE DESK IS BACK on the new servers. Still to do:
 1. Point the web address at the new server 1.
 2. Settings, Backups: connect Google Drive again (the login stays on the old server and was not in the zip).
 3. Settings: look at today's broker token, and register the new server's IP address at Groww before any real order.
NEXT
