#!/usr/bin/env bash
# On a server, as root: sets up the daily backup. deploy_backup.sh runs it over ssh.
#
#   sudo bash install_backup.sh 1     on server 1 (web desk): makes the backup at 9 PM, and answers the Backups page
#   sudo bash install_backup.sh 2     on server 2 (engines): hands its half to server 1, over the key the two already share
#   sudo bash install_backup.sh off   switches it off here (copies, keys and the Google login stay)
#
# It runs from a program of its own, so an import can't replace the program that is doing the import. New program:
# /tmp/optiondesk-backup.gz (left out: the one there stays). Nothing of the desk is restarted; the Backups card shows once
# the desk has restarted with its new program.
#
# Where things are: program /usr/local/lib/optiondesk-backup, config /etc/optiondesk-backup/config.json, recovery key,
# seal and Google login /etc/optiondesk-backup/secrets (root only), newest zip /var/lib/optiondesk-backup/here (root
# only), what the page shows /var/lib/optiondesk/status.json.
set -euo pipefail
UNITS=/etc/systemd/system
LIB=/usr/local/lib/optiondesk-backup
BIN="$LIB/optiondesk-backup"
ETC=/etc/optiondesk-backup
WORK=/var/lib/optiondesk-backup
PUBLIC=/var/lib/optiondesk
SERVICE="${SERVICE:-optionselling-desk}"
say() { printf -- '-- %s\n' "$*"; }
die() { printf 'STOPPED: %s\n' "$*" >&2; exit 1; }
[ "$(id -u)" = 0 ] || die "run it with sudo"
ALL="optiondesk-backup.timer optiondesk-backup-watch.timer optiondesk-backup-ask.path optiondesk-backup-boot.service"

case "${1:-}" in
  1 | 2) ;;
  off)
    for u in $ALL; do [ -f "$UNITS/$u" ] && systemctl disable --now --quiet "$u"; done
    rm -f "$UNITS/$SERVICE.service.d/90-backups.conf"
    systemctl daemon-reload
    say "off: no backup is made any more. The page's card goes with the desk's next restart."
    exit 0
    ;;
  *) die "which server: 1, 2 or off" ;;
esac
SERVER="$1"

# ---- the program
if [ -s /tmp/optiondesk-backup.gz ]; then
  install -d -m 755 "$LIB"
  gunzip -c /tmp/optiondesk-backup.gz >"$BIN.new"
  chmod 755 "$BIN.new"
  case "$("$BIN.new" backup --help)" in *"make a backup now"*) ;; *) false ;; esac || die "the new program does not run here, or knows no backup"
  mv -f "$BIN.new" "$BIN"
  rm -f /tmp/optiondesk-backup.gz
fi
[ -x "$BIN" ] || die "no $BIN and no /tmp/optiondesk-backup.gz"

# ---- its config
. /usr/local/sbin/engines-common.sh 2>/dev/null || true
install -d -m 700 "$ETC" "$ETC/secrets" "$WORK"
if [ "$SERVER" = 1 ]; then
  systemctl cat "$SERVICE" >/dev/null 2>&1 || die "$SERVICE does not run here"
  read -r -a A <<<"$(systemctl show "$SERVICE" -p ExecStart --value | sed -n 's/.*argv\[\]=\([^;]*\);.*/\1/p' | head -n1 | sed 's/ *$//')"
  arg() { local i; for ((i = 1; i < ${#A[@]}; i++)); do case "${A[$i]}" in "--$1") echo "${A[$((i + 1))]:-}" ;; "--$1="*) echo "${A[$i]#--"$1"=}" ;; esac; done; }
  RUN_AS="$(systemctl show "$SERVICE" -p User --value)"; RUN_AS="${RUN_AS:-root}"
  WD="$(systemctl show "$SERVICE" -p WorkingDirectory --value)"; WD="${WD:-/}"
  DB="$(arg db)"; [ -n "$DB" ] || die "$SERVICE has no --db argument"
  case "$DB" in /*) ;; *) DB="$WD/$DB" ;; esac
  DATA="$(dirname "$DB")"
  ROOT="$(dirname "$DATA")"
  [ "$(basename "$DATA")" = data ] && [ -d "$DATA" ] || die "the desk's database is not in a data folder: $DB"
  H="$(systemctl show "$SERVICE" -p Environment --value | tr ' ' '\n' | sed -n 's/^HOME=//p' | tail -n1)"
  H="${H:-$(getent passwd "$RUN_AS" | cut -d: -f6)}"
  TG="$(arg telegram-file)"; TG="${TG:-$H/.config/optionselling/telegram.json}"
  # everything the desk needs is in its one folder, or the backup would not be whole
  case "$H/" in "$ROOT"/*) ;; *) die "the desk's settings are in $H, outside $ROOT" ;; esac
  SSH_WORDS='[]'
  if [ -f "$UNITS/$SERVICE.service.d/70-engines-server2.conf" ]; then
    SSH_WORDS="[\"ssh\",\"-i\",\"$SYNC_SSH_KEY\",\"-o\",\"BatchMode=yes\",\"-o\",\"ConnectTimeout=10\",\"-o\",\"ServerAliveInterval=15\",\"-o\",\"ServerAliveCountMax=8\",\"-o\",\"UserKnownHostsFile=/root/.ssh/engines_known_hosts\",\"-o\",\"StrictHostKeyChecking=yes\",\"ubuntu@$S2_PRIVATE\"]"
  fi
  printf '{"server":1,"root":"%s","db":"%s","user":"%s","secrets":"%s","work":"%s","public":"%s","ssh":%s,"telegram":"%s"}\n' "$ROOT" "$DB" "$RUN_AS" "$ETC/secrets" "$WORK" "$PUBLIC" "$SSH_WORDS" "$TG" >"$ETC/config.json.new"
  install -d -m 700 -o "$RUN_AS" -g "$RUN_AS" "$DATA/backup-in"
else
  ROOT="${S2_ROOT:-/opt/engines}"; RUN_AS=desk
  [ -d "$ROOT/data" ] || die "no engines in $ROOT"
  printf '{"server":2,"root":"%s","user":"%s","secrets":"%s","work":"%s","public":"%s"}\n' "$ROOT" "$RUN_AS" "$ETC/secrets" "$WORK" "$PUBLIC" >"$ETC/config.json.new"
fi
chmod 600 "$ETC/config.json.new"
mv -f "$ETC/config.json.new" "$ETC/config.json"

# ---- its jobs
unit() { # name, description, word, what else in [Service]
  cat >"$UNITS/$1.service" <<UNIT
[Unit]
Description=Option Desk backup: $2
Wants=network-online.target
After=network-online.target
[Service]
Type=oneshot
ExecStart=$BIN backup $3
Environment=TZ=Asia/Kolkata MALLOC_ARENA_MAX=2
MemoryMax=300M
OOMScoreAdjust=500
UMask=0077
PrivateTmp=true
$4
UNIT
}
timer() { printf '[Unit]\nDescription=%s\n[Timer]\nOnCalendar=*-*-* %s Asia/Kolkata\nPersistent=%s\nAccuracySec=5s\n[Install]\nWantedBy=timers.target\n' "$2" "$3" "$4" >"$UNITS/$1.timer"; }
# an import that a restart of the server cut off is taken back as soon as it is up
unit optiondesk-backup-boot "after a restart of the server" boot "Nice=5"
printf '[Install]\nWantedBy=multi-user.target\n' >>"$UNITS/optiondesk-backup-boot.service"
ON="optiondesk-backup-boot.service"
if [ "$SERVER" = 1 ]; then
  unit optiondesk-backup "every evening" nightly "$(printf 'Nice=15\nCPUWeight=10\nIOSchedulingClass=idle')"
  timer optiondesk-backup "Option Desk backup, every evening at 9" 21:00:00 true
  unit optiondesk-backup-watch "was there one tonight" watch "Nice=15"
  timer optiondesk-backup-watch "Option Desk backup: a look whether tonight's was made" 22:45:00 false
  # the page's requests: files the desk leaves in its inbox
  unit optiondesk-backup-ask "what the page asks for" serve "Nice=5"
  printf '[Unit]\nDescription=Option Desk backup: requests of the page\n[Path]\nPathExistsGlob=%s/backup-in/*.req\n[Install]\nWantedBy=paths.target\n' "$DATA" >"$UNITS/optiondesk-backup-ask.path"
  install -d -m 755 "$UNITS/$SERVICE.service.d"
  printf '[Service]\nEnvironment=OPTIONDESK_BACKUP=%s/status.json\n' "$PUBLIC" >"$UNITS/$SERVICE.service.d/90-backups.conf"
  ON="$ON optiondesk-backup.timer optiondesk-backup-watch.timer optiondesk-backup-ask.path"
fi
systemctl daemon-reload
for u in $ON; do
  case "$u" in *.service) systemctl enable --quiet "$u" ;; *) systemctl enable --now --quiet "$u" ;; esac
done

# ---- does it work
if [ "$SERVER" = 1 ]; then
  "$BIN" backup look
  say "next: tonight at 9 PM, or Back up now in Settings, Backups"
fi
say "BACKUP DONE on server $SERVER"
