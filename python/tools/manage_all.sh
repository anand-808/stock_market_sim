#!/usr/bin/env bash
# The whole trade-management build in one command (points 15 to 17): tape, exits and adjustments, the master manager,
# the trade filter and the strategy reviewer on each.
#
#   bash python/tools/manage_all.sh TRADES.json CHART_DIR OUT_DIR
#
#   TRADES.json  the multi-day books (laptop_results/multiday_review_trades.json)
#   CHART_DIR    tools/fetch_chart_data.py's folder (bars/daily/*.csv)
#   OUT_DIR      work files; the reports go to OUT_DIR/reports, and only `INSTALL=1` replaces the desk's model file
#
# TAPE=file uses a tape that is already built (else it comes from the minute store). ROWS=0 trains on every row instead of
# 60,000 a model (slower: hours, not minutes). WORKERS=4 processes.
set -euo pipefail
[ $# -eq 3 ] || { sed -n '2,13p' "$0"; exit 2; }
trades="$(realpath "$1")"; chart="$(realpath "$2")"; mkdir -p "$3"; out="$(realpath "$3")"
cd "$(dirname "$0")/.."
py="${PYTHON:-python3}"; w="${WORKERS:-4}"; rows="${ROWS:-60000}"; tape="${TAPE:-$out/nifty_5m.npz}"
export OMP_NUM_THREADS=1
[ -s "$tape" ] || "$py" tools/build_manage_tape.py --out "$tape"
lab() { "$py" tools/run_manage_lab.py "$@" --tape "$tape" --trades "$trades" --out "$out/lab" --workers "$w"; }
mm()  { "$py" tools/run_master_manager.py "$@" --tape "$tape" --out "$out/master" --workers "$w" --rows "$rows"; }
mkdir -p "$out/lab" "$out/master"
lab replays; lab books; lab replays --late; lab books --late
mm world --chart "$chart"; mm rows; mm heads
mm policy --trades "$trades"; mm choose --trades "$trades"
if [ "${INSTALL:-0}" = 1 ]; then mm export --golden ../rust/crates/master/tests/golden/master_golden.txt
else mm export --to "$out/master_manager.txt"; fi
for job in rules filter master; do
    "$py" tools/run_manage_review.py "$job" --lab "$out/lab" --master "$out/master" --out "$out/reports" > "$out/$job.log"
done
echo "done: $out/reports"
