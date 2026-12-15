# Desk server benchmark

## Comparison

| metric | rust-banknifty |
|---|---|
| Startup s (process start → first /data/view OK) | 0.25 |
| Listening s (first /auth/status OK) | 0.07 |
| Cold first view ms | 77 |
| RSS after start MB (at first view) | 44 |
| Steady RSS MB, 1/5/10/25 tabs | 85 / 115 / 138 / 160 |
| Peak RSS MB (VmHWM, all runs incl. tight loop) | 171 |
| Idle CPU % (logged in, no tab, auto step off) | 0.2 |
| CPU-ms per view refresh, 1/5/10/25 tabs (all server CPU ÷ views) | 38 / 26 / 23 / 22 |
|   same, net of idle CPU | 34 / 24 / 23 / 22 |
| Avg CPU % (of one core), 1/5/10/25 tabs | 0.9 / 3.1 / 5.7 / 13.7 |
| View latency p50 ms, 1/5/10/25 tabs | 28 / 21 / 21 / 20 |
| View latency p95 ms, 1/5/10/25 tabs | 41 / 32 / 28 / 27 |
| View response KB gzip on the wire / raw JSON | 129 / 553 |
| Max views/s, one tab tight loop, no step (cached market) | 48.04 |
|   CPU-ms per view in that loop | 19 |
| Max views/s, one tab tight loop, step each view (new market) | 33.24 |
|   CPU-ms per view in that loop | 28 |
| Startup work after first view: s until quiet / CPU-ms | 35 / 2,312 |
| Failed requests (all runs) / SSE errors | 0 / 0 |
| Stop on SIGTERM s (runs needing SIGKILL after 10 s) | 0.0 (0 of 4) |
| Fresh empty database: first view s | – |
| Fresh empty database: one-time background work s / CPU-s | – / – |

Machine: Intel(R) Xeon(R) Processor @ 2.10GHz · 4 CPUs · 16087 MB · x86_64 · kernel 6.18.44-fc-v1782 · server pinned to one CPU with taskset

- **rust-banknifty**: `/home/claude/stock_market_sim/rust/target/release/optionselling-rs --underlying banknifty ui --host {host} --port {port} --db {db} --login-file {login} --no-telegram` (rev 22faacf4ec), scenario autorun, 60 s per run, 1 repeats, idle baseline 10 s, database fresh (empty) for every run, Accept-Encoding `gzip, deflate`

## Steady polling (N tabs, mean of repeats)

| build | tabs | views | CPU-ms/view | (each run) | CPU % | idle CPU % | view p50 / p95 / max ms | after-step p50 | repeat p50 | view KB wire / raw | RSS steady MB | peak RSS (HWM) MB | threads |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| rust-banknifty | 1 | 14 | 38 | 38 | 0.9 | 0.1 | 28 / 41 / 49 | 28 | – | 129 / 553 | 85 | 87 | 6 |
| rust-banknifty | 5 | 73 | 26 | 26 | 3.1 | 0.2 | 21 / 32 / 50 | 30 | 21 | 129 / 553 | 115 | 115 | 14 |
| rust-banknifty | 10 | 147 | 23 | 23 | 5.7 | 0.2 | 21 / 28 / 57 | 28 | 20 | 129 / 553 | 138 | 138 | 24 |
| rust-banknifty | 25 | 368 | 22 | 22 | 13.7 | 0.1 | 20 / 27 / 47 | 28 | 20 | 129 / 553 | 160 | 171 | 54 |

## Startup and throughput

| build | tabs runs | listen s | first view s | cold view ms (CPU ms) | RSS at first view MB | login ms | tight 'none' views/s (CPU-ms/view, p50 ms) | tight 'step' views/s (CPU-ms/view, p50 ms) |
|---|---|---|---|---|---|---|---|---|
| rust-banknifty | 1 | 0.07 | 0.25 | 76 (80) | 44 | 99 | 48.04 (19, 18) | 33.24 (28, 28) |
| rust-banknifty | 5 | 0.07 | 0.26 | 78 (70) | 44 | 100 | – | – |
| rust-banknifty | 10 | 0.07 | 0.25 | 72 (70) | 44 | 101 | – | – |
| rust-banknifty | 25 | 0.08 | 0.26 | 81 (70) | 44 | 101 | – | – |

## Endpoints (first successful run with the most tabs: count, p50 / p95 / max ms, mean KB wire / raw)

**rust-banknifty**, 25 tabs, repeat 1:

| endpoint | count | p50 | p95 | max | KB wire | KB raw | gzip-5 KB |
|---|---|---|---|---|---|---|---|
| GET / | 25 | 1 | 3 | 7 | 16.4 | 77.9 | 16.7 |
| GET /auth/status | 25 | 0 | 0 | 1 | 0.1 | 0.1 | 0.1 |
| GET /data/autorun | 375 | 1 | 2 | 3 | 0.3 | 0.3 | 0.2 |
| GET /data/broker | 25 | 0 | 0 | 0 | 1.6 | 1.6 | 0.6 |
| GET /data/groww | 25 | 0 | 0 | 1 | 0.3 | 0.3 | 0.2 |
| GET /data/indices | 25 | 0 | 0 | 1 | 0.4 | 0.4 | 0.2 |
| GET /data/notify | 25 | 0 | 0 | 0 | 0.9 | 0.9 | 0.5 |
| GET /data/simlab | 25 | 1 | 1 | 1 | 0.9 | 2.7 | 0.9 |
| GET static | 175 | 0 | 1 | 1 | 22.6 | 80.9 | 30.4 |
| POST /data/view[none] | 368 | 20 | 27 | 47 | 128.6 | 552.9 | 129.8 |

SSE /data/stream: 368 events, 180.2 KB over 60 s for 25 tabs.

