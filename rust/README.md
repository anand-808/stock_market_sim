# Rust port of the desk (`optionselling-rs`)

This folder is a full Rust port of the desk server that runs in production (`python -m optionselling.cli ui`)
and of its exit guard (`... exit-guard`). The browser front end (`rust/ui_static`, moved from `optionselling/ui_static`) is unchanged and
is built into the binary. Benchmarks against both Python branches are in
[bench/results/RESULTS.md](bench/results/RESULTS.md); how the port was checked is below.

## Results in one table

Measured on the same machine, one server pinned to one core, practice market, 90 s per run, twice
(full table and method: [bench/results/RESULTS.md](bench/results/RESULTS.md)). Python cloud-server and Rust
were measured again on 2026-12-14 after the live profile simulators came in (cloud-server 9050f59, rust-port
b386aec); the faster-desk column is from the first run.

| | Python cloud-server | Python perf/faster-desk | Rust |
|---|---|---|---|
| CPU per view refresh, 1 / 3 / 5 tabs | 323 / 262 / 248 ms | 284 / 139 / 109 ms | 50 / 30 / 26 ms |
| Average CPU, 1 / 3 / 5 tabs (% of one core) | 7.9 / 19.5 / 30.5 | 6.9 / 10.3 / 13.4 | 1.2 / 2.2 / 3.2 |
| Memory, 1 / 3 / 5 tabs | 139 / 142 / 146 MB | 142 / 135 / 139 MB | 74 / 86 / 96 MB |
| Startup to first view | 3.3 s | 3.5 s | 0.24 s |
| View latency p95, 5 tabs | 274 ms | 421 ms | 28 ms |
| First start on an empty database (background replay) | 210 s, 180 CPU-s | 199 s, 171 CPU-s | 30 s, 3 CPU-s |

On an E2.1.Micro (1/8 OCPU) the production Python desk uses about the whole sustained CPU budget with one
tab open and 2.5 to 4 times it with 3 to 5 tabs, so the VM is throttled and refreshes take seconds. Rust
stays at 0.1 to 0.4 times the budget. (The scaling assumes an E2 core 1.5 times slower than the test core;
run the benchmark on the server to replace that guess.)

## What was ported, and what stays Python

- Ported (57 runtime modules, about 29,000 lines of Python): the HTTP server and login, every `/data/...`
  route, the desk state and background work (autorun, collector, history fetch, option minutes, opening
  model, algo, credit shadow, watchdog, track record, Telegram), pricing, analyzer, volatility, regime,
  fall response, strategies, margin, buyer/seller risk, evaluator, picker, ranker, premium model, suggest,
  generator, simulator, sim lab (GTT, SL, target, trailing), backtest harness, exit guard, the Indstocks
  and Groww clients, session save/restore, export/import, SQLite store.
- Binary subcommands: `ui`, `exit-guard`, `watchdog`, `set-login`, `login-pass` (../deploy/LOGIN_GUARD.md), `telegram-setup`, `telegram-test`,
  with the same flags, files and environment variables as `optionselling.cli`.
- Stays Python: model training (`train`, `training-data`: scikit-learn, LightGBM, XGBoost, PyTorch) and the
  research commands (`backtest`, `study`, `fall-study`, ...). The Rust desk reads the same trained JSON files
  from `optionselling/trained/` under its working directory, else `python/optionselling/trained/` (with built-in copies as a fallback). Running any of those subcommands on
  the Rust binary prints the `python -m optionselling.cli <cmd>` to use instead (run it from `python/`).
- The minute-bar store uses a small binary file per series instead of Parquet (no pandas/pyarrow).
- The front end stays HTML/JS. Moving it to Rust (server-rendered pages or WebAssembly) would not make
  it faster: the browser part is light, and the cost was the server building the JSON view, which is now
  about 10 times cheaper. The Rust server does gzip the page and scripts (Python sent them uncompressed),
  so a page load moves about 14 KB instead of 65 KB for `/`. One place WebAssembly could help later is the
  phone build, which runs the Python desk in the browser through Pyodide.

## How it was checked

- 599 Rust tests: the Python test suite ported module by module, plus "golden" tests where the Python code
  was run on recorded inputs and the Rust code must give the same JSON (values within 1e-9, same key order).
  Random draws (Python `random`, numpy `default_rng`) are reproduced bit for bit.
- End to end: a scripted 201-request session (views with every option app.js sends, sim lab trades, SL and
  target hits, GTT, autorun, models, track record, export/import, fake broker) gives the same answers from
  the Python and Rust desks; the worst difference is 7e-12. It also passes with 14 save, stop and restore
  cycles in the middle. Five bugs were found and fixed in the port on the way.
- Run the tests: `cd rust && cargo test --workspace --release` (golden data is in `golden/data`, and the
  Python scripts that produced it are `python/golden/gen_*.py`).

Known differences from the Python desk:

- The simulator counts from the newest live chain, not from the one it was first loaded with ([PAYOFF_TODAY.md](../deploy/PAYOFF_TODAY.md)).
- The session file (`desk.session.pickle`, same name and place) is JSON, not a Python pickle. A Python
  session file is set aside on the first Rust start, so open practice positions from the Python desk do not
  carry over once. Same for desk exports with Python-pickled positions: their trade rows import, their
  positions don't. Everything else (database, login file, broker tokens, Telegram file) is shared as is.
- HTTP/1.1 keep-alive and gzip for static files (Python: HTTP/1.0, one request per connection).
- The broker client keeps one HTTPS connection per broker host open and reuses it (see below).
- A last-bit difference in numpy's SIMD `log` can move the GJR-GARCH fit by about 1e-7 relative on some
  histories; it is within the noise of the fit.

## Broker calls (Indstocks)

What the Python desk does, from `optionselling/feeds.py`: every call is a bare `requests.get(...)`, which
opens a new TCP connection and a new TLS handshake each time (no `Session`, no keep-alive). A chain refresh is
one `/market/option-chain` call per expiry (the two nearest plus any extras) with a 0.35 s pause between
them, then a `/market/quotes/ltp` call for VIX or futures when the stream doesn't give them: usually 3 calls
and at least 0.7 s of pauses per refresh. Groww calls are the same (`requests.request` per call).

The Rust client keeps one connection per host for the life of the process (keep-alive, gzip), so only the
first call pays the TCP and TLS handshake. Every call is timed into a small ring buffer (method, path,
status, ms, new connection or not, bytes).

What could not be measured here: this build machine cannot reach api.indstocks.com (outbound access is
limited to allowed hosts), and it is not in India, so the actual call latency has to be measured on the
server. A call under 50 ms is plausible from an Indian region once the connection is open; a new HTTPS
connection adds one TCP round trip plus the TLS handshake (one or two more round trips) on every Python call.
To see the split on the Oracle server (no token needed; it times the connection, not the API):

```bash
for i in 1 2 3; do curl -s -o /dev/null -w 'tcp %{time_connect}s  tls %{time_appconnect}s  first byte %{time_starttransfer}s  total %{time_total}s\n' https://api.indstocks.com/; done
```

`tls` minus `tcp` is the handshake that the Python desk pays on every call and the Rust desk pays once.
To compare reuse, `curl -s -o /dev/null -o /dev/null -w '%{time_total} %{num_connects}\n' URL URL` shows the
second call on the same connection.

## Building

A current stable Rust, built and tested with 1.97 (`curl https://sh.rustup.rs -sSf | sh`). No other system libraries: SQLite is built in,
TLS is rustls.

```bash
cd rust
cargo build --release -p app          # binary: target/release/optionselling-rs (about 13 MB)
cargo test --workspace --release      # optional
```

On the Oracle VMs:

- **Ampere A1 (ARM, aarch64)**: build on the VM itself with the commands above (about 5 to 10 minutes on
  one OCPU; give the build 2 GB of memory or swap). The result runs on any aarch64 Linux.
- **E2.1.Micro (AMD, x86_64, 1 GB)**: building there works with the 2 GB swap file that
  `cloud/server_setup.sh` creates but is very slow (well over 30 minutes) because of the 1/8 OCPU. It is
  quicker to build on any x86_64 Linux machine (or WSL on Windows) with the same commands and copy
  `target/release/optionselling-rs` to the server. For a binary that runs on any x86_64 Linux regardless of
  its C library, build `--target x86_64-unknown-linux-musl` after `rustup target add x86_64-unknown-linux-musl`.
- Cross-building for ARM from an x86 machine needs an aarch64 C compiler for the built-in SQLite
  (`cargo install cross` then `cross build --release -p app --target aarch64-unknown-linux-gnu`).

## Running it on the server in place of the Python desk

The binary takes the same arguments as the Python commands in the systemd units that
`cloud/server_setup.sh` writes, and uses the same database, login file and private settings folder. To try
it without changing the setup script:

```bash
sudo install -m 755 optionselling-rs /opt/optionselling/optionselling-rs
sudo systemctl edit optionselling-desk.service     # add the three lines below, save
#   [Service]
#   ExecStart=
#   ExecStart=/opt/optionselling/optionselling-rs ui --host 127.0.0.1 --port 8765 --db /opt/optionselling/data/desk.db --login-file /opt/optionselling/.config/optionselling/desk_login.json
sudo systemctl edit optionselling-exits.service    # same idea:
#   [Service]
#   ExecStart=
#   ExecStart=/opt/optionselling/optionselling-rs exit-guard --db /opt/optionselling/data/desk.db
sudo systemctl restart optionselling-desk optionselling-exits
```

(Use the paths from your units if you run extra desks under `/opt/optionselling/users/<name>`.) Caddy needs
no change. To go back to Python: `sudo systemctl revert optionselling-desk optionselling-exits` and restart
them. Back up `/opt/optionselling/data` first; the database format is unchanged, but the Rust session file
replaces the Python one (see Known differences).

## Bank Nifty

One process trades one index. Start the desk on Bank Nifty with `--underlying banknifty` (or
`OPTIONSELLING_UNDERLYING=banknifty`, as the Python study used); without either it is the Nifty desk, unchanged.

```bash
optionselling-rs --underlying banknifty ui --port 8766 --db data/telemetry_banknifty.db
```

On Bank Nifty the desk uses lot 30, strike step 100, spread wings 200 / condor 300 / butterfly 400 points, a
multi-day stop floor of 50 points, and its own default database (`data/telemetry_banknifty.db`). Models come from
`python/optionselling/trained/banknifty/` (built into the binary; a copy on disk wins as for Nifty): volatility
(GJR-GARCH), regime, fall, gap and the option estimator, plus the live intraday, BTST and multi-day models the
algo profiles use. Premium, move and ranker files are there too but their own files mark them as not used (no
edge after costs). There is no Bank Nifty starter-rule playbook (nothing passed the gate) and no
retrained opening model, so those parts stay off. Its BTST v2 model was not put through the strategy reviewer and runs on paper by choice. Expiries come from the recorded bhavcopy calendar, then the
last-Tuesday monthly rule. The live feed (INDstocks) asks for BANKNIFTY options and index 40000003, and the
charts use Bank Nifty's own index candles.

`python/golden/gen_banknifty.py` writes `golden/data/banknifty.json` from the Python study (numpy only), and
`crates/app/tests/golden_banknifty.rs` checks the Rust desk against it. Still Python only: training, the labs,
the data tools and the option-history download (`option_fetch`, Nifty only). The practice lab (SimLab)
still simulates a Nifty-sized market.

## Benchmarks

`python/bench/bench.py` starts a desk, logs in, plays N browser tabs doing what app.js does and samples the server
from `/proc`. `bench/run_all.sh` runs all three builds. Commands for running it on the server are in
[bench/README.md](bench/README.md); please stop the production desk while it runs.

## Layout

`crates/core` (shared types, Python-exact numerics and random numbers), `quant` (pricing, analyzer,
volatility, regime, fall response, move), `store` (SQLite, history, minute bars, news, watchdog), `misc`
(login, Telegram, footprint, algo risk, numpy rule core), `strat` (strategies, buyer, edge, carry, exits),
`feeds` (synthetic market, Indstocks, Groww, sessions, desk merge), `opening` (opening model, algo),
`master` (the master trade manager's model and watch-only log, standard library only),
`sim` (simulator, sim lab, harness, exit guard), `decide` (evaluator, picker, overnight, models view,
track record), `rank` (premium model, ranker, suggest, credit shadow, desk view, generator), `server`
(HTTP layer), `app` (desk state and the `optionselling-rs` binary). Porting rules: [PORTING.md](PORTING.md).
