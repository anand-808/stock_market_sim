# Bank Nifty desk under load (15 Dec 2026)

Desk: `optionselling-rs --underlying banknifty ui`, branch `banknifty` after the merge of main (22faacf), release
build, practice (synthetic) market, fresh database, `--no-telegram`, no broker tokens, inside a private network
namespace (loopback only): nothing could reach a broker, Telegram or NSE.

**Machine: a cloud VM, not Anand's laptop or the Oracle server.** Intel Xeon @ 2.10 GHz (virtualised), 4 vCPUs,
16 GB. The server was pinned to one CPU (`taskset -c 0`), the load generators ran on the other three, so the numbers
are "one core". Raw results: `rust-banknifty.json` / `.md` and `banknifty-stress-*.json` in this folder.

## 1. Browser tabs as the page uses them (`python/bench/bench.py`, scenario autorun)

Auto step on (a new market every 4 s), each tab polls `/data/autorun` and refreshes `/data/view` after each step,
SSE open. 60 s per run.

| tabs | CPU % of one core | CPU-ms per view | view p50 / p95 ms | RSS MB | failed requests |
|---|---|---|---|---|---|
| 1 | 0.9 | 38 | 28 / 41 | 85 | 0 |
| 5 | 3.1 | 26 | 21 / 32 | 115 | 0 |
| 10 | 5.7 | 23 | 21 / 28 | 138 | 0 |
| 25 | 13.7 | 22 | 20 / 27 | 160 | 0 |

Startup to first view 0.25 s; first start on an empty database does 35 s of background work (2.3 CPU-s). View
response 129 KB gzip (553 KB raw). Idle 0.2 % CPU. Stops on SIGTERM at once.

## 2. Ramp to the limit (`python/bench/banknifty_stress.py`)

Each client sends `POST /data/view` back to back, 20 s per level. **step** = a new simulated market on every
request (the whole Bank Nifty chain repriced: the high-rate tick feed); **none** = the same market (page refreshes).

| load | clients | views/s | latency p50 / p95 / p99 ms | errors | CPU % | CPU-ms/view | RSS MB |
|---|---|---|---|---|---|---|---|
| step | 1 | 33.3 | 30 / 35 / 44 | 0 | 92 | 28 | 85 |
| step | 4 | 34.1 | 117 / 141 / 217 | 0 | 99 | 29 | 157 |
| step | 8 | 36.3 | 204 / 463 / 600 | 0 | 99 | 27 | 223 |
| step | 16 | 34.9 | 450 / 991 / 1,307 | 0 | 99 | 28 | 338 |
| step | 32 | 36.7 | 892 / 1,886 / 2,654 | 0 | 99 | 27 | 520 |
| step | 64 | 38.4 | 1,819 / 3,731 / 5,568 | 0 | 100 | 26 | 609 |
| step | 128 | 39.9 | 3,919 / 7,759 / 11,127 | 0 | 99 | 25 | 647 |
| step | 160 | 38.7 | 3,905 / 7,820 / 11,387 | 32 clients refused | 99 | 26 | 657 |
| step | 200 | 36.2 | 4,106 / 8,581 / 12,400 | 72 clients refused | 99 | 27 | 663 |
| none | 1 | 50.5 | 19 / 23 / 27 | 0 | 89 | 18 | |
| none | 16 | 51.9 | 308 / 574 / 787 | 0 | 99 | 19 | |
| none | 128 | 57.4 | 2,479 / 4,974 / 7,418 | 0 | 99 | 17 | 671 |
| step + 100 SSE listeners | 8 | 35.8 | 212 / 434 / 554 | 0 | 99 | 28 | 673 |

Where it breaks:

- **CPU, at one client.** One core makes about 33-40 new markets a second (about 28 ms of CPU each) or about 50-57
  cached views a second. Past that, more clients only queue: latency grows in step with the number of clients and
  no request fails. A real tab asks for one view every 4 s, so one core carries about 130 tabs on the CPU alone
  (25 tabs measured: 14 % of a core).
- **Connections, at 128.** The server's connection cap (`max_connections`, 128) answers the 129th connection with
  503 and closes it. The 128 admitted clients keep being served; the error counts at 160 and 200 clients are the
  refused clients retrying (12,136 and 25,662 refused attempts). The server never crashed or stalled.
- **Memory, with many connections (allocator, not a leak).** RSS rises with the number of connection threads and
  stays up after they go (85 MB at 1 client, 520 MB at 32, 670 MB at 128). It is glibc's per-thread malloc arenas:
  with `MALLOC_ARENA_MAX=2` the same run stays at 121 MB with 8 clients and 152 MB with 32, at the same speed
  (`banknifty-stress-memory_arena2.json`). At a steady 8 clients RSS creeps about 3 MB per 1,000 new markets
  either way. Worth setting `Environment=MALLOC_ARENA_MAX=2` on a 1 GB server.
- **SSE**: 100 listeners connected cleanly, 0 errors, and cost nothing visible next to 8 stepping clients.

Not covered: the live broker feed (no credentials were used, and the network namespace would have stopped any
broker call), the Oracle server's slower CPU, and the laptop.
