# Desk server benchmark: Python (cloud-server, perf/faster-desk) vs Rust port

Run on 2026-12-14 with `rust/bench/run_all.sh` (commands in [../README.md](../README.md)), one build after
another, never two at once.

- **python-cloud-server**: origin/cloud-server at 868c391 (production), `python -m optionselling.cli ui`.
  Rerun the same day at 9050f59 (with the live profile simulators): see [combined.md](combined.md)
- **python-faster-desk**: origin/perf/faster-desk at 1ff7d1e (caches the heavy view sections per market frame)
- **rust**: `optionselling-rs ui`, branch rust-port at 7425971, `cargo build --release -p app`.
  Rerun at b386aec (live profile simulators ported): see [combined.md](combined.md). The tables below are
  the first run; combined.md has the rerun (Rust 50 / 30 / 26 CPU-ms per view, 74-96 MB; Python cloud-server
  323 / 262 / 248, 139-146 MB)

**Machine**: Intel(R) Xeon(R) Processor @ 2.10GHz (virtualised, exact model hidden), 4 vCPUs, 16 GB RAM,
x86_64, Linux 6.18, Python 3.13.18. Each server pinned to CPU 0 with `taskset`; the harness ran on CPUs 1-3.
Server and harness in a private network namespace (loopback only), `--no-telegram`, empty `HOME`.

**Workload**: practice (synthetic) market, server Auto step on at pace fast (a step every 4 s); 1, 3 and 5
browser tabs doing what app.js does (page load, `/data/stream` SSE, `GET /data/autorun?since=` every 4 s and
`POST /data/view` after each step), gzip and keep-alive, 90 s per run, each configuration run twice
(means shown). Every run starts from a fresh copy of the same database (made once by the production desk
on an empty database and kept after its track-record replay) and a fresh login made by the server's own
`set-login`. "a / b / c" = 1 / 3 / 5 tabs.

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

How to read it:

- *CPU-ms per view refresh* = all CPU the server used during the 90 s ÷ successful `/data/view` answers, so it
  includes the server's own stepping every 4 s, the `/data/autorun` polls, SSE and each tab's page load. It
  falls with more tabs because one step (and, in faster-desk and Rust, one computed view) serves every tab.
- *Max views/s* is one tab sending views back to back with auto step off: "no step" re-reads an unchanged
  market (faster-desk and Rust reuse the heavy sections), "step" makes a new market on every request.
- *Startup* = process start to the first successful `POST /data/view` (after login), on the prepared database.
  The last two rows are one extra start of each build on an empty database.
- Per-run figures, every endpoint's latency and sizes: [combined.md](combined.md) and the three JSON files.

## Scaling to an Oracle Always Free E2.1.Micro (1/8 OCPU, 1 GB)

Assumptions, not measured here:

1. E2.1.Micro is an AMD EPYC 7551 (Zen 1, about 2.0-2.5 GHz) VM with 1/8 OCPU: a sustained budget of
   about **12.5 % of one core** (125 CPU-ms per second), with short bursts above it allowed.
2. One E2 core is slower than one core of this Xeon for this code; take **k = 1.5** (plausible range
   1.2-2.0). Multiply CPU-ms and CPU % here by k. Run the harness on the server itself to replace k.
3. Memory does not scale with the CPU: RSS should be within a few MB on the server (same Python and Rust
   code; ARM builds differ slightly).

| on E2.1.Micro (k = 1.5) | python-cloud-server | python-faster-desk | rust |
|---|---|---|---|
| Avg CPU, 1 / 3 / 5 tabs, % of one core | 12.6 / 31.5 / 50.6 | 10.4 / 15.5 / 20.1 | 1.3 / 3.1 / 4.7 |
| Same, as a multiple of the 12.5 % budget | 1.0× / 2.5× / 4.0× | 0.8× / 1.2× / 1.6× | 0.1× / 0.25× / 0.4× |
| One new-market view once throttled to 1/8 core (CPU-ms × k × 8) | ~3.2 s | ~2.7 s | ~0.36 s |
| One unchanged-market view once throttled | ~2.7 s | ~0.5 s | ~0.25 s |
| Empty-database first start: replay at 1/8 core | ~34 min | ~34 min | ~36 s |
| Resident memory (on a 1 GB VM; assume roughly 600-700 MB left after the OS) | 135-150 MB | 135-156 MB | 70-95 MB |

So with one tab open, the production Python desk alone uses about the whole sustained CPU budget of an
E2.1.Micro and two or more tabs exceed it (the VM is then throttled and every refresh slows to seconds);
faster-desk roughly doubles the headroom at 3-5 tabs but a step still costs ~200 CPU-ms; the Rust port
stays under half the budget at 5 tabs and needs about 60 MB less memory. On an ARM A1 shape (Ampere
Altra, at least 1 full OCPU) k is about 1 and all three fit; Python still pays 2-3 s per cold start and the
3-minute (CPU-bound) replay on a new database.

## Things that differed between the servers

- **Answers**: the first `POST /data/view` and a `step` on the same database gave the same 48 top-level keys
  and equal values (tolerance 1e-6) from cloud-server and Rust; both about 543 KB of JSON, ~121-126 KB gzipped.
- **Static files**: the Python desk serves `/`, `app.js`, `style.css` and the other scripts uncompressed
  (72 KB on the wire per file on average, `GET /` 65 KB); Rust gzips them (20 KB average, `GET /` 14 KB).
  Rust's gzip of `/data/view` is a little larger (126 vs 121 KB), probably a lower compression level.
- **First view in each newly opened tab (Python)**: usually 2-3 s, like the cold first view, and with 5 tabs
  opening together it queued up to 4-8 s (the p95/max columns). In faster-desk's second repeat at 3 and 5
  tabs these first views were fast (max 259-330 ms), hence its uneven per-run CPU (184 vs 94 and 138 vs 79
  CPU-ms/view). Rust: max 52 ms.
- **Empty database**: the Python desk replays a year of forecasts in the background (199 s, ~170 CPU-s here,
  pinned at ~87 % of a core); Rust's one-time background pass (it also reports the replay as done) took 30 s and 3 CPU-s.
- **Threads**: Python 4-12, Rust 6-14 (a thread per open connection, SSE included). Rust's RSS grows
  with tabs (70 → 92 MB); Python's stays at 135-150 MB.
- No failed requests, no SSE errors, every server stopped on SIGTERM within 0.3 s in every run.
