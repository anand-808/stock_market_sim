#!/usr/bin/env bash
# A short load test on the Oracle server, safe for the live desk. Run it from a checkout of the repo on the
# laptop (the same ssh access as deploy/deploy_oracle.sh):
#
#   bash deploy/server_stress.sh ubuntu@<server-ip>          # SSH_OPTS="-i ~/.ssh/key" for a key file
#
# What it measures, in about 5 minutes:
#   1. the server as it runs now: CPU model and count, load, memory, and each desk process's memory and CPU
#      (the live desk with Bank Nifty and the selector's indices inside it, the exit guards, Bharat's desk)
#   2. the live desk from outside, without a login: 20 page loads one after another and 8 at a time
#      (/login and /style.css through Caddy and HTTPS), the times a browser waits
#   3. the server's own speed: python/bench/banknifty_stress.py starts a TEST Bank Nifty desk from the live binary
#      on a fresh database in a private network namespace (no broker, no Telegram, no internet, not the live data),
#      pinned to one CPU, and ramps 1-8 clients for 10 s each. The live desk shares the server's CPU while it runs,
#      so pages can be slower for those few minutes; it never touches the live desk's data or settings.
# Results: printed, and saved in ~/optiondesk_stress_<date-time>/ (summary.md and the raw JSON).
# Old numbers for comparison: rust/bench/results/BANKNIFTY_LOAD.md (15 Dec, a cloud VM, one core).
set -euo pipefail
HOST="${1:-${DEPLOY_HOST:-}}"
SERVICE="${DESK_SERVICE:-optionselling-desk}"
DESK_URL="${DESK_URL:-https://option-desk.duckdns.org}"
[ -n "$HOST" ] || { echo "usage: bash deploy/server_stress.sh user@server" >&2; exit 2; }
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
STAMP="$(date +%Y%m%d-%H%M%S)"
OUT="$HOME/optiondesk_stress_$STAMP"
mkdir -p "$OUT"
# shellcheck disable=SC2086
SSH=(ssh -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-} "$HOST")
# shellcheck disable=SC2086
SCP=(scp -q -o BatchMode=yes -o ConnectTimeout=15 ${SSH_OPTS:-})
say() { printf '\n== %s\n' "$*"; }

snapshot() {
  "${SSH[@]}" 'echo "cpu: $(nproc) x $(grep -m1 "model name" /proc/cpuinfo | cut -d: -f2 | sed "s/^ *//")"
echo "load: $(cut -d" " -f1-3 /proc/loadavg)"
free -m | awk "NR==2 {printf \"memory: %s MB used of %s, %s MB available\n\", \$3, \$2, \$7} NR==3 {printf \"swap: %s MB used of %s\n\", \$3, \$2}"
echo "desk processes (RSS MB, CPU % since start, command):"
ps -eo rss=,pcpu=,args= | grep "[o]ptionselling-rs" | awk "{rss=\$1; c=\$2; \$1=\"\"; \$2=\"\"; printf \"  %6.0f MB %5s%%  %s\n\", rss/1024, c, substr(\$0, 1, 150)}"
ps -eo rss=,args= | grep "[o]ptionselling-rs" | awk "{s+=\$1} END {printf \"  all desk processes: %.0f MB\n\", s/1024}"'
}

say "1. the server now"
snapshot | tee "$OUT/server_before.txt"

say "2. the live desk from outside (no login)"
timeit() {  # url count parallel -> one line of milliseconds
  local url="$1" n="$2" par="$3" i
  for ((i = 0; i < n; i++)); do
    if [ "$par" = 1 ]; then curl -s -o /dev/null -w '%{time_total}\n' --max-time 30 "$url"
    else curl -s -o /dev/null -w '%{time_total}\n' --max-time 30 "$url" & fi
    [ "$par" != 1 ] && [ $(((i + 1) % par)) = 0 ] && wait
  done
  wait
}
stats() { sort -n | awk '{a[NR]=$1*1000} END {if (NR==0) {print "no answers"; exit} printf "p50 %.0f ms, p95 %.0f ms, max %.0f ms (%d requests)\n", a[int(NR*0.5+0.5)], a[int(NR*0.95+0.5)], a[NR], NR}'; }
{
  for path in /login /style.css; do
    echo "$path one by one: $(timeit "$DESK_URL$path" 20 1 | stats)"
    echo "$path 8 at a time: $(timeit "$DESK_URL$path" 40 8 | stats)"
  done
} | tee "$OUT/live_pages.txt"

say "3. the server's own speed (a test desk, not the live one)"
BUNDLE="$(mktemp "${TMPDIR:-/tmp}/optiondesk-bench.XXXXXX")"
trap 'rm -f "$BUNDLE"' EXIT
tar czf "$BUNDLE" -C "$REPO" python/bench python/optionselling/trained
"${SCP[@]}" "$BUNDLE" "$HOST:/tmp/optiondesk-bench.tgz"
"${SSH[@]}" "sudo SERVICE='$SERVICE' bash -s" <<'REMOTE' | tee "$OUT/stress_log.txt"
set -euo pipefail
command -v python3 >/dev/null || { echo "STOPPED: no python3 on the server"; exit 1; }
command -v unshare >/dev/null && command -v taskset >/dev/null || { echo "STOPPED: unshare/taskset missing"; exit 1; }
BIN="$(systemctl show "$SERVICE" -p ExecStart --value | sed -n 's/.*argv\[\]=\([^ ;]*\).*/\1/p' | head -n1)"
[ -x "$BIN" ] || { echo "STOPPED: no desk binary found for $SERVICE"; exit 1; }
D="$(mktemp -d /tmp/optiondesk-bench.XXXXXX)"
tar xzf /tmp/optiondesk-bench.tgz -C "$D"
CPU=0; [ "$(nproc)" -gt 1 ] || CPU=-1
echo "test desk: $BIN, pinned to CPU $CPU, fresh database in $D"
nice -n 5 python3 -I "$D/python/bench/banknifty_stress.py" --bin "$BIN" --repo "$D" --cpu "$CPU" --seconds 10 \
  --step-levels 1,2,4,8 --none-levels 1,4 --sse 20 --out "$D/result.json" || echo "STRESS FAILED (exit $?)"
cat "$D/result.json" > /tmp/optiondesk-bench-result.json 2>/dev/null || true
rm -rf "$D" /tmp/optiondesk-bench.tgz
REMOTE
"${SCP[@]}" "$HOST:/tmp/optiondesk-bench-result.json" "$OUT/stress.json" 2>/dev/null || echo "no stress result came back"
"${SSH[@]}" "rm -f /tmp/optiondesk-bench-result.json" || true

say "4. the server after the test"
snapshot | tee "$OUT/server_after.txt"

say "summary (old numbers: 15 Dec, cloud VM, one Xeon core, rust/bench/results/BANKNIFTY_LOAD.md)"
python3 - "$OUT/stress.json" <<'PY' | tee "$OUT/summary.md"
import json, sys
old = {("step", 1): (33.3, 30, 35), ("step", 2): (None, None, None), ("step", 4): (34.1, 117, 141), ("step", 8): (36.3, 204, 463),
       ("none", 1): (50.5, 19, 23), ("none", 4): (None, None, None)}
try:
    d = json.load(open(sys.argv[1]))
except Exception as e:
    print(f"no stress result to summarise ({e})"); sys.exit(0)
phases = d.get("phases") or d.get("results") or (d if isinstance(d, list) else [])
print("| load | clients | views/s now | p50 / p95 ms now | CPU-ms per view now | views/s 15 Dec | p50 / p95 ms 15 Dec |")
print("|---|---|---|---|---|---|---|")
for p in phases:
    if not isinstance(p, dict) or "clients" not in p:
        continue
    o = old.get((p.get("action"), p.get("clients")), (None, None, None))
    sse = f" + {p['sse']} SSE" if p.get("sse") else ""
    print(f"| {p.get('action')}{sse} | {p.get('clients')} | {p.get('rps')} | {p.get('p50_ms')} / {p.get('p95_ms')} | "
          f"{p.get('cpu_ms_per_view')} | {o[0] or '-'} | {(str(o[1]) + ' / ' + str(o[2])) if o[1] else '-'} |")
for k in ("first_view_s", "cold_view_ms", "settled_s", "idle_cpu_pct", "peak_rss_mb_vmhwm"):
    if k in d:
        print(f"- {k}: {d[k]}")
PY
echo
echo "saved in $OUT"
