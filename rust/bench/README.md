# Desk server benchmark

`python/bench/bench.py` (Python standard library only) starts a desk server itself, logs in like the browser and plays N
browser tabs doing what `rust/ui_static/app.js` does on the Market page with the practice
(synthetic) market, while it samples the server's process tree from `/proc` every second. It works the
same for the Python desk (`python -m optionselling.cli ui`) and the Rust port (`optionselling-rs ui`),
which take the same flags. `run_all.sh` runs the three builds one after another and writes
`results/`. Results from this machine are in [results/RESULTS.md](results/RESULTS.md).

## What one run does

1. New temp folder: empty `HOME` (no broker tokens, no Telegram file), a copy of the database given with
   `--db`, and a login file made by the server's own `set-login --password-stdin`. Proxy variables point
   at a dead local port and, where `unshare -n` works (root or user namespaces), the harness and server run
   in a private network namespace with loopback only, so nothing can reach brokers, Telegram or NSE.
   Servers run with `--no-telegram`.
2. Start the server pinned to one CPU (`taskset -c 0`; the harness moves itself to the other CPUs).
   Startup time = process start to the first successful `POST /data/view` (after login and `GET /`).
3. Settle: wait (up to 120 s) until the server uses under 3 % of a core over 5 s, so one-time startup work
   is not counted as steady load. Then 10 s idle baseline (logged in, no tab, auto step off).
4. `POST /data/autorun {"on": true, "pace": "fast"}` (the Auto step switch with the server background
   on: a step every 4 s), then N tabs, staggered over 4 s, for `--duration` seconds. Each tab:
   - page load: `GET /` and the 7 static files, `/auth/status`, `/data/notify`, `/data/broker`,
     `/data/groww?sync=0&segment=FNO`, `/data/indices?for=simlab`, `/data/simlab?source_mode=synthetic`,
     opens `/data/stream` (SSE, kept open), `GET /data/autorun`, then `POST /data/view` (action `none`);
   - every 4 s: `GET /data/autorun?since=<seq>` and, when the server's step counter moved,
     `POST /data/view` with action `none` (`followServer` / `catchUp` in app.js).
   The view body is `requestBody()` of a fresh tab: `{"settings": {}, "templates": {}, "custom": null,
   "after_days": 1, "risk_limits": {}, "edge_window_days": 1, "carry_sessions": 1, "evaluate":
   {"key": "short_straddle", "holding": "intraday"}, "picker": {"rank": false, "suggest": false},
   "generator": {"show": false}, "chain_expiry": null, "source": {"mode": "synthetic", "action": ...}}`.
   All tabs share one cookie jar (one browser), keep-alive connections and `Accept-Encoding: gzip, deflate`.
5. After the 1-tab runs: auto step off, then 30 s of one tab sending `POST /data/view` back to back with
   action `none` (market unchanged) and 30 s with action `step` (a new market every request): max views/s.
6. SIGTERM, SIGKILL after 10 s; the time to exit is recorded.

Per run it records: startup / listen time, cold first view, CPU (utime+stime of the process tree, so
threads and children count) for idle, settle, load and the tight loops, CPU-ms per view refresh (all
server CPU during the load ÷ successful views, so the server's own stepping, `/data/autorun` polls and SSE
are included; also given net of the idle rate), average CPU %, latency p50/p95/max per endpoint, response
sizes on the wire and decompressed plus a gzip-5 probe, RSS sampled every second (steady = median of the
second half of the load), VmHWM (peak), threads, SSE events and errors, failed requests.

## Reproduce on the server

Do this when the production desk is idle (or stop it): its CPU use would land on the same core. One
build at a time; the harness itself needs ~30 MB and a little CPU.

```bash
# 0. Sources: the repository on branch rust-port, plus worktrees of the two Python branches.
cd ~/stock_market_sim
git fetch origin
git worktree add ~/bench-wt/cloud-server origin/cloud-server
git worktree add ~/bench-wt/faster-desk origin/perf/faster-desk
#    The Python desk's own dependencies must be importable by python3 (the same venv as production:
#    use that venv's python3 to run the harness, or activate it first).

# 1. Rust binary (needs cargo; ~3 min on 4 cores, much longer on an E2.1.Micro: build elsewhere for the
#    same CPU architecture and copy target-bench/release/optionselling-rs over if you prefer).
cd ~/stock_market_sim/rust
CARGO_TARGET_DIR=$PWD/target-bench cargo build --release -p app

# 2. All three, one after another (about 45-50 min with the defaults below).
cd ~/stock_market_sim
REPO=$PWD PY_CLOUD=~/bench-wt/cloud-server PY_FAST=~/bench-wt/faster-desk \
RS_BIN=$PWD/rust/target-bench/release/optionselling-rs \
DURATION=90 REPEATS=2 TABS=1,3,5 TIGHT=30 CPU=0 \
  rust/bench/run_all.sh 2>&1 | tee bench.log
#    On a machine with one vCPU use CPU=-1 (no pinning). PROBE=0 skips the empty-database start
#    (saves ~7 min). ONLY=rust (or python-cloud-server, python-faster-desk) runs one build.

# 3. One table from any result files
python3 python/bench/bench.py report rust/bench/results/python-cloud-server.json \
    rust/bench/results/python-faster-desk.json rust/bench/results/rust.json --out rust/bench/results/combined.md
```

`run_all.sh` first makes `results/warm.db` if it is missing: one start of the production desk
(`cloud-server`) on an empty database, kept once its track-record replay (a year of forecasts) is done.
Every run of every build then starts from a fresh copy of that file, so all three see the same data. With
`--fresh-probe` (on by default, `PROBE=1`) each build is also started once on an empty database to record
its first view and how long its one-time background work runs (the Python desk's replay: ~3.5 min of one
core here).

A single build by hand:

```bash
python3 python/bench/bench.py run --tree ~/bench-wt/cloud-server --label python-cloud-server \
  --cmd '{python} -m optionselling.cli ui --host {host} --port {port} --db {db} --login-file {login} --no-telegram' \
  --set-login '{python} -m optionselling.cli set-login --username {user} --login-file {login} --password-stdin' \
  --db rust/bench/results/warm.db --tabs 1,3,5 --duration 90 --repeats 2 --out /tmp/py.json --md /tmp/py.md

python3 python/bench/bench.py run --cwd ~/stock_market_sim --label rust \
  --cmd "$PWD/rust/target-bench/release/optionselling-rs ui --host {host} --port {port} --db {db} --login-file {login} --no-telegram" \
  --set-login "$PWD/rust/target-bench/release/optionselling-rs set-login --username {user} --login-file {login} --password-stdin" \
  --db rust/bench/results/warm.db --tabs 1,3,5 --duration 90 --repeats 2 --out /tmp/rs.json --md /tmp/rs.md
```

Other options: `--scenario step|refresh|idle` (page timer stepping every 4 s / refresh without a new
market / no views), `--samples` (keep the per-second `/proc` samples in the JSON), `--keep` (keep each
run's temp folder with `server.log`), `--isolate-net off`, `--companion CMD` (sample another process, e.g.
the exit guard, beside the server). `python3 python/bench/bench.py run --help` lists all.

The Rust binary must run with the repository as its working directory (it reads
`optionselling/trained/` or `python/optionselling/trained/`); its static files are embedded at build time.
