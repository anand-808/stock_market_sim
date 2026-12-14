# Desk server benchmark

## Comparison

| metric | python-cloud-server | python-faster-desk | rust |
|---|---|---|---|
| Startup s (process start → first /data/view OK) | 3.23 | 3.47 | 0.23 |
| Listening s (first /auth/status OK) | 0.41 | 0.42 | 0.06 |
| Cold first view ms | 2,622 | 2,819 | 78 |
| RSS after start MB (at first view) | 134 | 123 | 39 |
| Steady RSS MB, 1/3/5 tabs | 135 / 141 / 149 | 142 / 135 / 139 | 70 / 83 / 92 |
| Peak RSS MB (VmHWM, all runs incl. tight loop) | 150 | 156 | 95 |
| Idle CPU % (logged in, no tab, auto step off) | 0.4 | 0.3 | 0.4 |
| CPU-ms per view refresh, 1/3/5 tabs (all server CPU ÷ views) | 344 / 283 / 278 | 284 / 139 / 109 | 35 / 28 / 25 |
|   same, net of idle CPU | 332 / 277 / 275 | 272 / 134 / 106 | 23 / 24 / 21 |
| Avg CPU % (of one core), 1/3/5 tabs | 8.4 / 21.0 / 33.7 | 6.9 / 10.3 / 13.4 | 0.9 / 2.1 / 3.1 |
| View latency p50 ms, 1/3/5 tabs | 246 / 224 / 220 | 191 / 45 / 43 | 27 / 22 / 20 |
| View latency p95 ms, 1/3/5 tabs | 326 / 382 / 873 | 245 / 332 / 421 | 33 / 33 / 32 |
| View response KB gzip on the wire / raw JSON | 121 / 543 | 122 / 543 | 126 / 543 |
| Max views/s, one tab tight loop, no step (cached market) | 4.31 | 23.97 | 43.91 |
|   CPU-ms per view in that loop | 226 | 39 | 21 |
| Max views/s, one tab tight loop, step each view (new market) | 3.62 | 4.43 | 31.12 |
|   CPU-ms per view in that loop | 267 | 222 | 30 |
| Startup work after first view: s until quiet / CPU-ms | 5 / 12 | 5 / 12 | 5 / 20 |
| Failed requests (all runs) / SSE errors | 0 / 0 | 0 / 0 | 0 / 0 |
| Stop on SIGTERM s (runs needing SIGKILL after 10 s) | 0.2 (0 of 6) | 0.3 (0 of 6) | 0.0 (0 of 6) |
| Fresh empty database: first view s | 3.70 | 4.17 | 0.34 |
| Fresh empty database: one-time background work s / CPU-s | 199 / 169 | 199 / 171 | 30 / 3 |

Machine: Intel(R) Xeon(R) Processor @ 2.10GHz · 4 CPUs · 16087 MB · x86_64 · kernel 6.18.44-fc-v1607 · server pinned to one CPU with taskset

- **python-cloud-server**: `{python} -m optionselling.cli ui --host {host} --port {port} --db {db} --login-file {login} --no-telegram` (rev 868c3914e0), scenario autorun, 90 s per run, 2 repeats, idle baseline 10 s, database fresh copy of /home/claude/stock_market_sim/rust/bench/results/warm.db for every run, Accept-Encoding `gzip, deflate`, one-time preparation 199 s / 169 CPU-s
- **python-faster-desk**: `{python} -m optionselling.cli ui --host {host} --port {port} --db {db} --login-file {login} --no-telegram` (rev 1ff7d1ee65), scenario autorun, 90 s per run, 2 repeats, idle baseline 10 s, database fresh copy of /home/claude/stock_market_sim/rust/bench/results/warm.db for every run, Accept-Encoding `gzip, deflate`, one-time preparation 199 s / 171 CPU-s
- **rust**: `/home/claude/stock_market_sim/rust/target-bench/release/optionselling-rs ui --host {host} --port {port} --db {db} --login-file {login} --no-telegram` (rev 7425971ba6), scenario autorun, 90 s per run, 2 repeats, idle baseline 10 s, database fresh copy of /home/claude/stock_market_sim/rust/bench/results/warm.db for every run, Accept-Encoding `gzip, deflate`, one-time preparation 30 s / 3 CPU-s

## Steady polling (N tabs, mean of repeats)

| build | tabs | views | CPU-ms/view | (each run) | CPU % | idle CPU % | view p50 / p95 / max ms | after-step p50 | repeat p50 | view KB wire / raw | RSS steady MB | peak RSS (HWM) MB | threads |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| python-cloud-server | 1 | 22 | 344 | 344 / 345 | 8.4 | 0.3 | 246 / 326 / 2,248 | 246 | – | 121 / 543 | 135 | 136 | 5 |
| python-cloud-server | 3 | 67 | 283 | 267 / 298 | 21.0 | 0.4 | 224 / 382 / 3,242 | 220 | 229 | 121 / 543 | 141 | 141 | 7 |
| python-cloud-server | 5 | 110 | 278 | 251 / 305 | 33.7 | 0.3 | 220 / 873 / 7,924 | 222 | 219 | 121 / 543 | 149 | 150 | 12 |
| python-faster-desk | 1 | 22 | 284 | 277 / 291 | 6.9 | 0.3 | 191 / 245 / 2,146 | 191 | – | 120 / 544 | 142 | 143 | 5 |
| python-faster-desk | 3 | 67 | 139 | 184 / 94 | 10.3 | 0.3 | 45 / 332 / 4,676 | 170 | 39 | 123 / 542 | 135 | 151 | 8 |
| python-faster-desk | 5 | 111 | 109 | 138 / 79 | 13.4 | 0.3 | 43 / 421 / 6,020 | 195 | 39 | 123 / 543 | 139 | 156 | 12 |
| rust | 1 | 22 | 35 | 36 / 35 | 0.9 | 0.3 | 27 / 33 / 35 | 27 | – | 126 / 543 | 70 | 74 | 6 |
| rust | 3 | 67 | 28 | 26 / 30 | 2.1 | 0.3 | 22 / 33 / 40 | 28 | 20 | 126 / 543 | 83 | 85 | 10 |
| rust | 5 | 111 | 25 | 24 / 26 | 3.1 | 0.6 | 20 / 32 / 52 | 28 | 19 | 126 / 543 | 92 | 95 | 14 |

## Startup and throughput

| build | tabs runs | listen s | first view s | cold view ms (CPU ms) | RSS at first view MB | login ms | tight 'none' views/s (CPU-ms/view, p50 ms) | tight 'step' views/s (CPU-ms/view, p50 ms) |
|---|---|---|---|---|---|---|---|---|
| python-cloud-server | 1 | 0.42 | 3.61 | 2,971 (2,930) | 135 | 213 | 4.31 (226, 224) | 3.62 (267, 237) |
| python-cloud-server | 3 | 0.42 | 3.19 | 2,549 (2,505) | 134 | 208 | – | – |
| python-cloud-server | 5 | 0.38 | 2.91 | 2,347 (2,295) | 135 | 177 | – | – |
| python-faster-desk | 1 | 0.47 | 3.88 | 3,190 (3,150) | 130 | 221 | 23.97 (39, 40) | 4.43 (222, 197) |
| python-faster-desk | 3 | 0.41 | 3.64 | 2,946 (2,920) | 119 | 273 | – | – |
| python-faster-desk | 5 | 0.37 | 2.89 | 2,321 (2,295) | 119 | 192 | – | – |
| rust | 1 | 0.06 | 0.24 | 81 (80) | 40 | 93 | 43.91 (21, 20) | 31.12 (30, 29) |
| rust | 3 | 0.06 | 0.23 | 75 (75) | 39 | 94 | – | – |
| rust | 5 | 0.05 | 0.22 | 77 (65) | 38 | 89 | – | – |

## Endpoints (first successful run with the most tabs: count, p50 / p95 / max ms, mean KB wire / raw)

**python-cloud-server**, 5 tabs, repeat 1:

| endpoint | count | p50 | p95 | max | KB wire | KB raw | gzip-5 KB |
|---|---|---|---|---|---|---|---|
| GET / | 5 | 1 | 2 | 2 | 64.6 | 64.6 | 14.0 |
| GET /auth/status | 5 | 1 | 1 | 1 | 0.1 | 0.1 | 0.1 |
| GET /data/autorun | 113 | 2 | 5 | 33 | 0.3 | 0.3 | 0.2 |
| GET /data/broker | 5 | 1 | 1 | 1 | 1.6 | 1.6 | 0.6 |
| GET /data/groww | 5 | 1 | 1 | 1 | 0.3 | 0.3 | 0.2 |
| GET /data/indices | 5 | 1 | 1 | 1 | 0.4 | 0.4 | 0.2 |
| GET /data/notify | 5 | 1 | 1 | 1 | 0.7 | 0.7 | 0.4 |
| GET /data/simlab | 5 | 1 | 5 | 6 | 0.9 | 2.7 | 0.9 |
| GET static | 35 | 1 | 1 | 2 | 72.3 | 72.3 | 26.5 |
| POST /data/view[none] | 111 | 210 | 519 | 4,377 | 121.2 | 543.0 | 124.5 |

SSE /data/stream: 111 events, 54.4 KB over 90 s for 5 tabs.

**python-faster-desk**, 5 tabs, repeat 1:

| endpoint | count | p50 | p95 | max | KB wire | KB raw | gzip-5 KB |
|---|---|---|---|---|---|---|---|
| GET / | 5 | 2 | 2 | 2 | 64.6 | 64.6 | 14.0 |
| GET /auth/status | 5 | 1 | 1 | 2 | 0.1 | 0.1 | 0.1 |
| GET /data/autorun | 113 | 2 | 6 | 99 | 0.3 | 0.3 | 0.2 |
| GET /data/broker | 5 | 1 | 1 | 1 | 1.6 | 1.6 | 0.6 |
| GET /data/groww | 5 | 1 | 1 | 1 | 0.3 | 0.3 | 0.2 |
| GET /data/indices | 5 | 1 | 2 | 2 | 0.4 | 0.4 | 0.2 |
| GET /data/notify | 5 | 1 | 1 | 1 | 0.7 | 0.7 | 0.4 |
| GET /data/simlab | 5 | 2 | 6 | 7 | 0.9 | 2.7 | 0.9 |
| GET static | 35 | 1 | 2 | 3 | 72.3 | 72.3 | 26.5 |
| POST /data/view[none] | 111 | 42 | 605 | 6,020 | 119.7 | 542.9 | 126.1 |

SSE /data/stream: 111 events, 54.4 KB over 90 s for 5 tabs.

**rust**, 5 tabs, repeat 1:

| endpoint | count | p50 | p95 | max | KB wire | KB raw | gzip-5 KB |
|---|---|---|---|---|---|---|---|
| GET / | 5 | 1 | 3 | 3 | 13.7 | 64.6 | 14.0 |
| GET /auth/status | 5 | 0 | 0 | 0 | 0.1 | 0.1 | 0.1 |
| GET /data/autorun | 113 | 2 | 3 | 3 | 0.3 | 0.3 | 0.2 |
| GET /data/broker | 5 | 0 | 0 | 0 | 1.6 | 1.6 | 0.6 |
| GET /data/groww | 5 | 0 | 0 | 0 | 0.3 | 0.3 | 0.2 |
| GET /data/indices | 5 | 0 | 0 | 0 | 0.4 | 0.4 | 0.2 |
| GET /data/notify | 5 | 0 | 0 | 0 | 0.7 | 0.7 | 0.4 |
| GET /data/simlab | 5 | 0 | 1 | 1 | 0.9 | 2.7 | 0.9 |
| GET static | 35 | 0 | 1 | 1 | 20.4 | 72.3 | 26.5 |
| POST /data/view[none] | 111 | 20 | 34 | 52 | 125.7 | 543.0 | 126.1 |

SSE /data/stream: 111 events, 54.4 KB over 90 s for 5 tabs.

