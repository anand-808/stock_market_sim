# Desk server benchmark

## Comparison

| metric | rust |
|---|---|
| Startup s (process start → first /data/view OK) | 0.24 |
| Listening s (first /auth/status OK) | 0.06 |
| Cold first view ms | 79 |
| RSS after start MB (at first view) | 40 |
| Steady RSS MB, 1/3/5 tabs | 74 / 86 / 96 |
| Peak RSS MB (VmHWM, all runs incl. tight loop) | 97 |
| Idle CPU % (logged in, no tab, auto step off) | 0.7 |
| CPU-ms per view refresh, 1/3/5 tabs (all server CPU ÷ views) | 50 / 30 / 26 |
|   same, net of idle CPU | 23 / 21 / 20 |
| Avg CPU % (of one core), 1/3/5 tabs | 1.2 / 2.2 / 3.2 |
| View latency p50 ms, 1/3/5 tabs | 28 / 20 / 20 |
| View latency p95 ms, 1/3/5 tabs | 31 / 28 / 28 |
| View response KB gzip on the wire / raw JSON | 126 / 543 |
| Max views/s, one tab tight loop, no step (cached market) | 47.49 |
|   CPU-ms per view in that loop | 19 |
| Max views/s, one tab tight loop, step each view (new market) | 33.37 |
|   CPU-ms per view in that loop | 27 |
| Startup work after first view: s until quiet / CPU-ms | 5 / 42 |
| Failed requests (all runs) / SSE errors | 0 / 0 |
| Stop on SIGTERM s (runs needing SIGKILL after 10 s) | 0.0 (0 of 6) |
| Fresh empty database: first view s | 0.25 |
| Fresh empty database: one-time background work s / CPU-s | 30 / 3 |

Machine: Intel(R) Xeon(R) Processor @ 2.10GHz · 4 CPUs · 16087 MB · x86_64 · kernel 6.18.44-fc-v1607 · server pinned to one CPU with taskset

- **rust**: `/home/claude/stock_market_sim/rust/target-bench/release/optionselling-rs ui --host {host} --port {port} --db {db} --login-file {login} --no-telegram` (rev b386aecd87), scenario autorun, 90 s per run, 2 repeats, idle baseline 10 s, database fresh copy of /home/claude/stock_market_sim/rust/bench/results/warm.db for every run, Accept-Encoding `gzip, deflate`, one-time preparation 30 s / 3 CPU-s

## Steady polling (N tabs, mean of repeats)

| build | tabs | views | CPU-ms/view | (each run) | CPU % | idle CPU % | view p50 / p95 / max ms | after-step p50 | repeat p50 | view KB wire / raw | RSS steady MB | peak RSS (HWM) MB | threads |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| rust | 1 | 22 | 50 | 51 / 49 | 1.2 | 0.7 | 28 / 31 / 37 | 28 | – | 126 / 543 | 74 | 81 | 7 |
| rust | 3 | 67 | 30 | 30 / 30 | 2.2 | 0.7 | 20 / 28 / 34 | 27 | 19 | 126 / 543 | 86 | 88 | 11 |
| rust | 5 | 111 | 26 | 25 / 26 | 3.2 | 0.7 | 20 / 28 / 36 | 27 | 19 | 126 / 543 | 96 | 97 | 15 |

## Startup and throughput

| build | tabs runs | listen s | first view s | cold view ms (CPU ms) | RSS at first view MB | login ms | tight 'none' views/s (CPU-ms/view, p50 ms) | tight 'step' views/s (CPU-ms/view, p50 ms) |
|---|---|---|---|---|---|---|---|---|
| rust | 1 | 0.06 | 0.25 | 82 (75) | 40 | 99 | 47.49 (19, 18) | 33.37 (27, 27) |
| rust | 3 | 0.06 | 0.24 | 79 (75) | 41 | 99 | – | – |
| rust | 5 | 0.06 | 0.23 | 75 (75) | 41 | 100 | – | – |

## Endpoints (first successful run with the most tabs: count, p50 / p95 / max ms, mean KB wire / raw)

**rust**, 5 tabs, repeat 1:

| endpoint | count | p50 | p95 | max | KB wire | KB raw | gzip-5 KB |
|---|---|---|---|---|---|---|---|
| GET / | 5 | 1 | 1 | 1 | 14.0 | 66.0 | 14.3 |
| GET /auth/status | 5 | 0 | 0 | 0 | 0.1 | 0.1 | 0.1 |
| GET /data/autorun | 113 | 1 | 3 | 3 | 0.3 | 0.3 | 0.2 |
| GET /data/broker | 5 | 0 | 0 | 0 | 1.6 | 1.6 | 0.6 |
| GET /data/groww | 5 | 0 | 0 | 0 | 0.3 | 0.3 | 0.2 |
| GET /data/indices | 5 | 0 | 0 | 0 | 0.4 | 0.4 | 0.2 |
| GET /data/notify | 5 | 0 | 0 | 0 | 0.7 | 0.7 | 0.4 |
| GET /data/simlab | 5 | 1 | 1 | 1 | 0.9 | 2.7 | 0.9 |
| GET static | 35 | 0 | 0 | 0 | 20.6 | 73.2 | 26.6 |
| POST /data/view[none] | 111 | 19 | 27 | 33 | 125.7 | 543.0 | 126.1 |

SSE /data/stream: 111 events, 54.4 KB over 90 s for 5 tabs.

