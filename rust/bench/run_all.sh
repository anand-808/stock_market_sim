#!/usr/bin/env bash
# Run the three desk servers one after another through python/bench/bench.py and write rust/bench/results/.
# Paths are this machine's; override with the environment variables below (see README.md).
set -euo pipefail

REPO=${REPO:-/home/claude/stock_market_sim}
PY_CLOUD=${PY_CLOUD:-/home/claude/bench-wt/cloud-server}      # worktree of origin/cloud-server
PY_FAST=${PY_FAST:-/home/claude/bench-wt/faster-desk}         # worktree of origin/perf/faster-desk
RS_BIN=${RS_BIN:-$REPO/rust/target-bench/release/optionselling-rs}
WARM_DB=${WARM_DB:-$REPO/rust/bench/results/warm.db}          # made once by the Python desk (see README)
DURATION=${DURATION:-90}
REPEATS=${REPEATS:-2}
TABS=${TABS:-1,3,5}
TIGHT=${TIGHT:-30}
CPU=${CPU:-0}                  # CPU to pin the server to; -1 = no pinning (a 1-vCPU machine)
PROBE=${PROBE:-1}              # 1 = also time a start on an empty database (Python: ~3.5 min of replay each)
ONLY=${ONLY:-all}              # all | python-cloud-server | python-faster-desk | rust
OUT=${OUT:-$REPO/rust/bench/results}
BENCH="python3 $REPO/python/bench/bench.py"
COMMON=(--tabs "$TABS" --duration "$DURATION" --repeats "$REPEATS" --tight "$TIGHT" --cpu "$CPU")
[ "$PROBE" = 1 ] && COMMON+=(--fresh-probe)
want() { [ "$ONLY" = all ] || [ "$ONLY" = "$1" ]; }
mkdir -p "$OUT"

PY_UI='{python} -m optionselling.cli ui --host {host} --port {port} --db {db} --login-file {login} --no-telegram'
PY_LOGIN='{python} -m optionselling.cli set-login --username {user} --login-file {login} --password-stdin'

if [ ! -f "$WARM_DB" ]; then
  # One start of the production desk on an empty database, kept once its track-record replay is done.
  $BENCH run --tree "$PY_CLOUD" --label prepare --cmd "$PY_UI" --set-login "$PY_LOGIN" --cpu "$CPU" \
    --prepare --save-prepared "$WARM_DB" --tabs "" --out "$OUT/prepare.json"
fi

want python-cloud-server && $BENCH run --tree "$PY_CLOUD" --label python-cloud-server --cmd "$PY_UI" --set-login "$PY_LOGIN" \
  --db "$WARM_DB" "${COMMON[@]}" --out "$OUT/python-cloud-server.json" --md "$OUT/python-cloud-server.md"

want python-faster-desk && $BENCH run --tree "$PY_FAST" --label python-faster-desk --cmd "$PY_UI" --set-login "$PY_LOGIN" \
  --db "$WARM_DB" "${COMMON[@]}" --out "$OUT/python-faster-desk.json" --md "$OUT/python-faster-desk.md"

# The Rust binary looks for optionselling/trained under its working directory: run it from the repository.
want rust && $BENCH run --cwd "$REPO" --label rust \
  --cmd "$RS_BIN ui --host {host} --port {port} --db {db} --login-file {login} --no-telegram" \
  --set-login "$RS_BIN set-login --username {user} --login-file {login} --password-stdin" \
  --db "$WARM_DB" "${COMMON[@]}" --out "$OUT/rust.json" --md "$OUT/rust.md"

FILES=()
for f in python-cloud-server python-faster-desk rust; do [ -f "$OUT/$f.json" ] && FILES+=("$OUT/$f.json"); done
$BENCH report "${FILES[@]}" --out "$OUT/combined.md" > /dev/null
echo "done: $OUT"
