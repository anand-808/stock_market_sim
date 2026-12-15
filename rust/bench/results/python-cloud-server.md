# Desk server benchmark

## Comparison

| metric | python-cloud-server |
|---|---|
| Startup s (process start → first /data/view OK) | 3.25 |
| Listening s (first /auth/status OK) | 0.40 |
| Cold first view ms | 2,621 |
| RSS after start MB (at first view) | 137 |
| Steady RSS MB, 1/3/5 tabs | 139 / 142 / 146 |
| Peak RSS MB (VmHWM, all runs incl. tight loop) | 148 |
| Idle CPU % (logged in, no tab, auto step off) | 1.8 |
| CPU-ms per view refresh, 1/3/5 tabs (all server CPU ÷ views) | 323 / 262 / 248 |
|   same, net of idle CPU | 243 / 239 / 234 |
| Avg CPU % (of one core), 1/3/5 tabs | 7.9 / 19.5 / 30.5 |
| View latency p50 ms, 1/3/5 tabs | 237 / 235 / 235 |
| View latency p95 ms, 1/3/5 tabs | 279 / 284 / 274 |
| View response KB gzip on the wire / raw JSON | 127 / 543 |
| Max views/s, one tab tight loop, no step (cached market) | 4.05 |
|   CPU-ms per view in that loop | 241 |
| Max views/s, one tab tight loop, step each view (new market) | 3.84 |
|   CPU-ms per view in that loop | 254 |
| Startup work after first view: s until quiet / CPU-ms | 5 / 108 |
| Failed requests (all runs) / SSE errors | 0 / 0 |
| Stop on SIGTERM s (runs needing SIGKILL after 10 s) | 0.2 (0 of 6) |
| Fresh empty database: first view s | 3.70 |
| Fresh empty database: one-time background work s / CPU-s | 210 / 180 |

Machine: Intel(R) Xeon(R) Processor @ 2.10GHz · 4 CPUs · 16087 MB · x86_64 · kernel 6.18.44-fc-v1607 · server pinned to one CPU with taskset

- **python-cloud-server**: `{python} -m optionselling.cli ui --host {host} --port {port} --db {db} --login-file {login} --no-telegram` (rev 9050f59fbf), scenario autorun, 90 s per run, 2 repeats, idle baseline 10 s, database fresh copy of /home/claude/stock_market_sim/rust/bench/results/warm.db for every run, Accept-Encoding `gzip, deflate`, one-time preparation 210 s / 180 CPU-s

## Steady polling (N tabs, mean of repeats)

| build | tabs | views | CPU-ms/view | (each run) | CPU % | idle CPU % | view p50 / p95 / max ms | after-step p50 | repeat p50 | view KB wire / raw | RSS steady MB | peak RSS (HWM) MB | threads |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| python-cloud-server | 1 | 22 | 323 | 334 / 312 | 7.9 | 1.9 | 237 / 279 / 336 | 237 | – | 127 / 543 | 139 | 140 | 5 |
| python-cloud-server | 3 | 67 | 262 | 269 / 255 | 19.5 | 1.7 | 235 / 284 / 349 | 231 | 235 | 127 / 543 | 142 | 143 | 7 |
| python-cloud-server | 5 | 111 | 248 | 251 / 244 | 30.5 | 1.7 | 235 / 274 / 342 | 233 | 236 | 127 / 543 | 146 | 148 | 9 |

## Startup and throughput

| build | tabs runs | listen s | first view s | cold view ms (CPU ms) | RSS at first view MB | login ms | tight 'none' views/s (CPU-ms/view, p50 ms) | tight 'step' views/s (CPU-ms/view, p50 ms) |
|---|---|---|---|---|---|---|---|---|
| python-cloud-server | 1 | 0.41 | 3.35 | 2,684 (2,640) | 137 | 248 | 4.05 (241, 239) | 3.84 (254, 237) |
| python-cloud-server | 3 | 0.38 | 3.19 | 2,595 (2,550) | 137 | 217 | – | – |
| python-cloud-server | 5 | 0.40 | 3.20 | 2,584 (2,535) | 137 | 212 | – | – |

## Endpoints (first successful run with the most tabs: count, p50 / p95 / max ms, mean KB wire / raw)

**python-cloud-server**, 5 tabs, repeat 1:

| endpoint | count | p50 | p95 | max | KB wire | KB raw | gzip-5 KB |
|---|---|---|---|---|---|---|---|
| GET / | 5 | 2 | 2 | 2 | 66.0 | 66.0 | 14.3 |
| GET /auth/status | 5 | 1 | 1 | 1 | 0.1 | 0.1 | 0.1 |
| GET /data/autorun | 113 | 1 | 2 | 12 | 0.3 | 0.3 | 0.2 |
| GET /data/broker | 5 | 1 | 7 | 8 | 1.6 | 1.6 | 0.6 |
| GET /data/groww | 5 | 1 | 1 | 1 | 0.3 | 0.3 | 0.2 |
| GET /data/indices | 5 | 1 | 1 | 1 | 0.4 | 0.4 | 0.2 |
| GET /data/notify | 5 | 1 | 1 | 1 | 0.7 | 0.7 | 0.4 |
| GET /data/simlab | 5 | 1 | 5 | 6 | 0.9 | 2.7 | 0.9 |
| GET static | 35 | 1 | 1 | 7 | 73.2 | 73.2 | 26.6 |
| POST /data/view[none] | 111 | 237 | 279 | 342 | 126.5 | 542.8 | 126.1 |

SSE /data/stream: 112 events, 54.9 KB over 90 s for 5 tabs.

