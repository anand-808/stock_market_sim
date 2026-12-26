#!/usr/bin/env bash
# On a server, as root: sets up or switches off the recorders' systemd timers. deploy_recorders.sh runs it over ssh.
#
#   sudo bash install_recorders.sh quotes movers flow cues closes calendar predictions stocks stock_algo benchmarks   # these jobs here, any other one off
#   sudo bash install_recorders.sh none                                    # all off (the recorded files stay)
#
# Afterwards on the server: sudo recorders check | status | off
#
# The recorders run from a binary of their own, optionselling-recorder next to the desk's: the desk and the engines
# are neither replaced nor restarted. New binary: /tmp/optionselling-recorder.gz (left out: the one there stays).
#
# Each job is a process of its own that ends when it is done. It gets the desk's user, folder and broker login, runs
# at the lowest priority, may use 160 MB at most, and is the first to go if the server runs out of memory.
set -euo pipefail
UNITS="${UNITS:-/etc/systemd/system}"
SERVICE="${SERVICE:-optionselling-desk}"
S2_ROOT="${S2_ROOT:-/opt/engines}"
TOOL="${TOOL:-/usr/local/sbin/recorders}"
say() { printf -- '-- %s\n' "$*"; }
die() { printf 'STOPPED: %s\n' "$*" >&2; exit 1; }
ALL="quotes movers flow cues closes calendar predictions stocks stock_algo benchmarks"
[ $# -gt 0 ] || die "name the jobs: $ALL, or none"
for j in "$@"; do case " $ALL none " in *" $j "*) ;; *) die "no job called $j; there are $ALL" ;; esac; done

# ---- which server this is
ENVS=("TZ=Asia/Kolkata" "MALLOC_ARENA_MAX=2")
INDEX_DBS="" # index:database, for the predictions
if [ -d "$S2_ROOT/data" ] && ls "$S2_ROOT"/data/desk_*.db >/dev/null 2>&1; then
  WHERE="server 2 (engines)"
  RUN_AS=desk; WD="$S2_ROOT"; BIN="$S2_ROOT/optionselling-recorder"; DATA="$S2_ROOT/data"; RW="$DATA $S2_ROOT/.config"
  ENVS+=("HOME=$S2_ROOT" "OPTIONSELLING_BROKER_STEM=desk")
  for db in "$DATA"/desk_*.db; do k="$(basename "$db" .db)"; [ "$k" = desk_niftynxt50 ] || INDEX_DBS="$INDEX_DBS ${k#desk_}:$db"; done # Next 50 is off the desk
  DB="$DATA/desk_banknifty.db"; [ -f "$DB" ] || DB="$(ls "$DATA"/desk_*.db | head -n1)"
else
  WHERE="server 1 (desk)"
  systemctl cat "$SERVICE" >/dev/null 2>&1 || die "neither the engines nor $SERVICE run here"
  read -r -a A <<<"$(systemctl show "$SERVICE" -p ExecStart --value | sed -n 's/.*argv\[\]=\([^;]*\);.*/\1/p' | head -n1 | sed 's/ *$//')"
  DB=""
  for ((i = 1; i < ${#A[@]}; i++)); do case "${A[$i]}" in --db) DB="${A[$((i + 1))]:-}" ;; --db=*) DB="${A[$i]#--db=}" ;; esac; done
  [ -n "$DB" ] || die "$SERVICE has no --db argument"
  RUN_AS="$(systemctl show "$SERVICE" -p User --value)"; RUN_AS="${RUN_AS:-root}"
  WD="$(systemctl show "$SERVICE" -p WorkingDirectory --value)"; WD="${WD:-/}"
  case "$DB" in /*) ;; *) DB="$WD/$DB" ;; esac
  BIN="$(dirname "${A[0]}")/optionselling-recorder"; DATA="$(dirname "$DB")"; RW="$DATA"
  for kv in $(systemctl show "$SERVICE" -p Environment --value); do
    case "$kv" in HOME=* | OPTIONSELLING_TRAINED_DIR=* | OPTIONSELLING_SECRETS_DIR=* | OPTIONSELLING_BROKER_STEM=*) ENVS+=("$kv") ;; esac
  done
  INDEX_DBS="nifty:$DB"
  # Bank Nifty and the others run inside this desk unless the engines moved to server 2
  if [ ! -f "/etc/systemd/system/$SERVICE.service.d/70-engines-server2.conf" ]; then
    stem="$(basename "$DB" .db)"
    for x in "$DATA/${stem}"_*.db; do
      if [ -f "$x" ] && [ "$x" = "${x%_niftynxt50.db}" ]; then k="$(basename "$x" .db)"; INDEX_DBS="$INDEX_DBS ${k#"${stem}"_}:$x"; fi
    done
  fi
fi
say "$WHERE: user $RUN_AS, database $DB, recorded files in $DATA/recorder"

# ---- the binary
if [ "$1" != none ]; then
  if [ -s /tmp/optionselling-recorder.gz ]; then
    gunzip -c /tmp/optionselling-recorder.gz >"$BIN.new"
    chmod 755 "$BIN.new"
    ("$BIN.new" record 2>&1 || true) | grep -q "choose a job" || die "the new binary does not run here, or has no recorders"
    mv -f "$BIN.new" "$BIN"
  fi
  [ -x "$BIN" ] || die "no $BIN and no /tmp/optionselling-recorder.gz"
fi

# ---- the timers
when() {
  # every day: the jobs know the market calendar, so a holiday or a plain weekend ends at once and a session on a
  # Saturday or Sunday (Budget day, Muhurat) is not missed
  local h d="*-*-*" z="Asia/Kolkata"
  case "$1" in
    # it runs from the open to the close; the later times start it again if it stopped (a restart of the server), and
    # those after the close are for an evening session (Muhurat)
    quotes) for h in 09:14 10:12 11:12 12:12 13:12 14:12 17:12 18:12 19:12; do echo "OnCalendar=$d $h:00 $z"; done ;;
    # the same, a little later, so that the option quotes read the day's instrument list first
    movers) for h in 09:14 10:14 11:14 12:14 13:14 14:14 15:31 17:14 18:14 19:14; do echo "OnCalendar=$d $h:20 $z"; done ;;
    # the broker's figures, then the exchange's; the morning one picks up a file that came late
    flow) for h in 15:40 19:45 07:30; do echo "OnCalendar=$d $h:00 $z"; done; echo "Persistent=true" ;;
    cues) for h in 08:00 08:30 08:45 09:00 09:07 15:31 15:35; do echo "OnCalendar=$d $h:00 $z"; done ;;
    # New York ends at 01:30 or 02:30, Tokyo at 12:00; the later ones are for a source that answered late
    closes) for h in 07:45 08:50 12:20 12:50 14:30; do echo "OnCalendar=$d $h:00 $z"; done; echo "Persistent=true" ;;
    calendar) for h in 08:10 20:00; do echo "OnCalendar=$d $h:00 $z"; done; echo "Persistent=true" ;;
    predictions) echo "OnCalendar=$d 16:10:00 $z"; echo "Persistent=true" ;;
    # the second time is for a day whose candles came late; it does nothing when the first one worked
    stocks) for h in 16:25 18:40; do echo "OnCalendar=$d $h:00 $z"; done ;;
    # all session; the later times start it again if it stopped, and it goes on with the trades it has open
    stock_algo) for h in 08:50 09:50 10:50 11:50 12:50 13:50 14:50 16:50 17:50 18:50; do echo "OnCalendar=$d $h:00 $z"; done ;;
    # once a week, when nothing trades
    benchmarks) echo "OnCalendar=Sat *-*-* 07:30:00 $z"; echo "Persistent=true" ;;
  esac
}
wanted() { case " $JOBS " in *" $1 "*) return 0 ;; esac; return 1; }
JOBS="$*"
for j in $ALL; do
  u="optiondesk-record-$j"
  if ! wanted "$j"; then
    # switched off; its unit files stay, and nothing starts them
    if [ -f "$UNITS/$u.timer" ]; then
      systemctl disable --now --quiet "$u.timer" || true
      systemctl stop --quiet "$u.service" || true
      say "$j: off"
    fi
    continue
  fi
  {
    printf '[Unit]\nDescription=Option Desk recorder: %s\nAfter=network-online.target\nWants=network-online.target\n' "$j"
    printf '[Service]\nType=oneshot\nUser=%s\nWorkingDirectory=%s\n' "$RUN_AS" "$WD"
    printf 'Environment=%s\n' "${ENVS[@]}"
    if [ "$j" = predictions ]; then
      # one index after the other; '-': one that fails does not stop the next
      for e in $INDEX_DBS; do echo "ExecStart=-$BIN --underlying ${e%%:*} record predictions --db ${e#*:}"; done
      echo "TimeoutStartSec=30min"
    else
      echo "ExecStart=$BIN record $j --db $DB"
      if [ "$j" = quotes ] || [ "$j" = movers ] || [ "$j" = stock_algo ]; then echo "TimeoutStartSec=8h"; else echo "TimeoutStartSec=90min"; fi
    fi
    cat <<UNIT
Nice=15
CPUWeight=10
IOSchedulingClass=idle
MemoryMax=160M
OOMScoreAdjust=900
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ReadWritePaths=$RW
UNIT
  } >"$UNITS/$u.service"
  { printf '[Unit]\nDescription=Option Desk recorder times: %s\n[Timer]\n' "$j"; when "$j"; printf 'AccuracySec=5s\n[Install]\nWantedBy=timers.target\n'; } >"$UNITS/$u.timer"
done
systemctl daemon-reload
for j in $ALL; do
  if wanted "$j"; then systemctl enable --now --quiet "optiondesk-record-$j.timer"; say "$j: on"; fi
done
if [ "$JOBS" = none ]; then say "all recorders off"; exit 0; fi

# ---- `sudo recorders check`, and any job by hand
{
  echo '#!/usr/bin/env bash'
  echo '# sudo recorders check: asks every source once from this server and says which answer (saves nothing)'
  echo '# sudo recorders status: when each job runs next, and what the last runs said'
  echo '# sudo recorders off: undo, no recorder runs any more (the recorded files stay)'
  echo '# sudo recorders JOB [options]: runs a job now; for predictions name the index first: sudo recorders nifty predictions'
  printf 'cd %q || exit 1\n' "$WD"
  printf 'run=(sudo -H -u %q env' "$RUN_AS"
  printf ' %q' "${ENVS[@]}" "$BIN"
  printf ')\ncase "${1:-check}" in\n'
  echo "  status) systemctl list-timers 'optiondesk-record-*' --no-pager; journalctl -u 'optiondesk-record-*' --since '-3 days' -o short --no-pager | grep -E ' (quotes|movers|flow|cues|closes|calendar|stocks|stock_algo|benchmarks|predictions [a-z0-9]+): ' | tail -n 40 ;;"
  printf '  off) exec bash %q none ;;\n' "$TOOL-install"
  for e in $INDEX_DBS; do printf '  %s) shift; exec "${run[@]}" --underlying %s record "$1" --db %q "${@:2}" ;;\n' "${e%%:*}" "${e%%:*}" "${e#*:}"; done
  printf '  *) exec "${run[@]}" record "${1:-check}" --db %q "${@:2}" ;;\nesac\n' "$DB"
} >"$TOOL"
chmod 755 "$TOOL"
if [ "$0" != "$TOOL-install" ]; then install -m 755 "$0" "$TOOL-install"; fi
say "next: sudo recorders check   (which sources answer from this server)"
say "RECORDERS DONE"
