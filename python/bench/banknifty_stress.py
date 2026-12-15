#!/usr/bin/env python3
"""Load test for the Bank Nifty desk (optionselling-rs --underlying banknifty ui) on the practice market.

Usage (from the repository root, after cargo build --release in rust/):
  python3 -I python/bench/banknifty_stress.py --bin rust/target/release/optionselling-rs --repo . --out /tmp/bn.json
  (add --cpu -1 to leave the server unpinned; --step-levels / --none-levels / --seconds / --sse change the ramp)

Runs inside a private network namespace (loopback only) so the desk cannot reach a broker, Telegram or NSE.
Reuses the client, /proc sampling and login helpers of python/bench/bench.py.

Phases, each against one server pinned to one CPU:
  step ramp   C clients each POST /data/view action "step" back to back: every request makes a new
              simulated market (a new tick for the whole chain), so this is the high-rate tick feed.
  none ramp   C clients each POST /data/view action "none" back to back (cached market: page refreshes).
  sse + step  many /data/stream (SSE) listeners kept open while 8 step clients drive the market.
Per phase: throughput, latency p50/p95/p99/max, errors (non-200 or no answer), server CPU (% of one core)
and memory (RSS, peak), threads.
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ap = argparse.ArgumentParser()
ap.add_argument("--bin", required=True)
ap.add_argument("--repo", required=True)
ap.add_argument("--cpu", default="0")
ap.add_argument("--seconds", type=float, default=20.0)
ap.add_argument("--step-levels", default="1,2,4,8,16,32,64,96,128,160,200")
ap.add_argument("--none-levels", default="1,4,16,64,128")
ap.add_argument("--sse", type=int, default=100)
ap.add_argument("--out", required=True)
ap.add_argument("--inner", action="store_true")
args = ap.parse_args()

if not args.inner:
    os.execvp("unshare", ["unshare", "-n", sys.executable, "-I", os.path.abspath(__file__), *sys.argv[1:], "--inner"])

spec = importlib.util.spec_from_file_location("bench", Path(args.repo) / "python/bench/bench.py")
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)
bench.bring_up_loopback()

# The harness's /proc helpers on this machine
CLK = bench.CLK_TCK

run_dir = Path(tempfile.mkdtemp(prefix="bn-load-"))
home = run_dir / "home"
home.mkdir()
db, login = run_dir / "desk.db", run_dir / "login.json"
env = bench.server_env(home, [])
p = subprocess.run([args.bin, "set-login", "--username", bench.USERNAME, "--login-file", str(login), "--password-stdin"],
                   input=(bench.PASSWORD + "\n").encode(), env=env, cwd=args.repo, capture_output=True)
assert p.returncode == 0, p.stderr
port = bench.free_port()
log = open(run_dir / "server.log", "wb")
cmd = [args.bin, "--underlying", "banknifty", "ui", "--host", bench.HOST, "--port", str(port), "--db", str(db),
       "--login-file", str(login), "--no-telegram"]
if args.cpu != "-1":
    cmd = ["taskset", "-c", args.cpu] + cmd
    os.sched_setaffinity(0, {c for c in range(os.cpu_count()) if str(c) != args.cpu})
t_start = time.monotonic()
proc = subprocess.Popen(cmd, env=env, cwd=args.repo, stdout=log, stderr=subprocess.STDOUT)
pid = proc.pid
if args.cpu != "-1":
    # taskset execs the binary, so the pid stays the server's
    pass

rec = bench.Recorder(time.monotonic())
jar: dict = {}
c0 = bench.Client(port, jar, rec, 0, "gzip, deflate")
deadline = time.monotonic() + 120
while True:
    try:
        s = socket.create_connection((bench.HOST, port), timeout=1)
        s.close()
        break
    except OSError:
        if time.monotonic() > deadline or proc.poll() is not None:
            raise SystemExit("server did not start: " + (run_dir / "server.log").read_text()[-2000:])
        time.sleep(0.05)
st, _, raw = c0.request("POST", "/auth/login", {"username": bench.USERNAME, "password": bench.PASSWORD})
assert st == 200, (st, raw[:200])
st, _, raw = c0.request("GET", "/data/underlying")
underlying = json.loads(raw)
ts = time.monotonic()
st, _, raw = c0.request("POST", "/data/view", bench.view_body("none"))
cold_ms = (time.monotonic() - ts) * 1000
first_view_s = time.monotonic() - t_start
view0 = json.loads(raw)
assert st == 200, (st, raw[:300])
print(f"up: {underlying} first view {first_view_s:.2f}s cold {cold_ms:.0f} ms spot {view0.get('spot')}", flush=True)


def snap():
    return bench.tree_snapshot(pid)


def settle(max_s=180, pct=3.0):
    t0 = time.monotonic()
    a = snap()
    while time.monotonic() - t0 < max_s:
        time.sleep(5)
        b = snap()
        used = (b["ticks"] - a["ticks"]) / CLK / 5 * 100
        a = b
        if used < pct:
            return time.monotonic() - t0
    return None


settled_s = settle()
print(f"settled after {settled_s}s", flush=True)
idle_a = snap()
time.sleep(10)
idle_b = snap()
idle_pct = (idle_b["ticks"] - idle_a["ticks"]) / CLK / 10 * 100


def pctl(v, q):
    if not v:
        return None
    v = sorted(v)
    k = min(len(v) - 1, max(0, int(round(q / 100 * (len(v) - 1)))))
    return v[k]


def phase(name, conc, action, seconds, sse=0):
    stop = threading.Event()
    lat, errs, codes = [], [], {}
    lock = threading.Lock()
    sse_readers = []
    for i in range(sse):
        r = bench.SSEReader(port, jar, "gzip, deflate")
        r.start()
        sse_readers.append(r)
    if sse:
        time.sleep(2)

    def worker(i):
        prec = bench.Recorder(rec.t0)
        c = bench.Client(port, jar, prec, i, "gzip, deflate", timeout=60)
        while not stop.is_set():
            t = time.monotonic()
            st, _, _ = c.request("POST", "/data/view", bench.view_body(action))
            dt = time.monotonic() - t
            with lock:
                codes[st] = codes.get(st, 0) + 1
                if st == 200:
                    lat.append(dt * 1000)
                else:
                    errs.append(st)
            if st != 200:
                time.sleep(0.05)
        c.close()

    rss_peak, threads_peak, cpu_series = 0, 0, []
    a = snap()
    t0 = time.monotonic()
    ths = [threading.Thread(target=worker, args=(i,), daemon=True) for i in range(conc)]
    for t in ths:
        t.start()
    prev = a
    while time.monotonic() - t0 < seconds:
        time.sleep(1)
        b = snap()
        rss_peak = max(rss_peak, b["rss_kb"])
        threads_peak = max(threads_peak, b.get("threads", 0))
        cpu_series.append((b["ticks"] - prev["ticks"]) / CLK * 100)
        prev = b
    stop.set()
    b = snap()
    wall = time.monotonic() - t0
    for t in ths:
        t.join(timeout=70)
    for r in sse_readers:
        r.stop()
    sse_events = sum(getattr(r, "events", 0) for r in sse_readers)
    sse_errors = sum(len(r.errors) for r in sse_readers)
    sse_connected = sum(1 for r in sse_readers if r.connects and not r.errors)
    n = len(lat)
    out = {
        "phase": name, "clients": conc, "action": action, "sse": sse, "seconds": round(wall, 1),
        "ok": n, "errors": len(errs), "codes": {str(k): v for k, v in codes.items()},
        "rps": round(n / wall, 2),
        "p50_ms": round(pctl(lat, 50), 1) if n else None, "p95_ms": round(pctl(lat, 95), 1) if n else None,
        "p99_ms": round(pctl(lat, 99), 1) if n else None, "max_ms": round(max(lat), 1) if n else None,
        "cpu_pct": round((b["ticks"] - a["ticks"]) / CLK / wall * 100, 1),
        "cpu_ms_per_view": round((b["ticks"] - a["ticks"]) / CLK * 1000 / n, 1) if n else None,
        "rss_mb_end": round(b["rss_kb"] / 1024, 1), "rss_mb_peak": round(rss_peak / 1024, 1),
        "threads_peak": threads_peak, "sse_events": sse_events if sse else None, "sse_errors": sse_errors if sse else None, "sse_clean": sse_connected if sse else None,
        "server_alive": proc.poll() is None,
    }
    print(json.dumps(out), flush=True)
    time.sleep(3)
    return out


results = []
for c in [int(x) for x in args.step_levels.split(",") if x]:
    results.append(phase("step", c, "step", args.seconds))
    if proc.poll() is not None:
        break
for c in [int(x) for x in args.none_levels.split(",") if x]:
    if proc.poll() is not None:
        break
    results.append(phase("none", c, "none", args.seconds))
if args.sse and proc.poll() is None:
    results.append(phase("sse+step", 8, "step", args.seconds, sse=args.sse))

end = snap()
stop_t = time.monotonic()
proc.terminate()
try:
    proc.wait(10)
except subprocess.TimeoutExpired:
    proc.kill()
summary = {
    "underlying": underlying, "first_view_s": round(first_view_s, 2), "cold_view_ms": round(cold_ms, 0),
    "settled_s": settled_s, "idle_cpu_pct": round(idle_pct, 2), "peak_rss_mb_vmhwm": end.get("hwm_kb", 0) / 1024,
    "stop_s": round(time.monotonic() - stop_t, 2), "exit": proc.returncode, "cpu": args.cpu,
    "machine": bench.machine(), "phases": results,
    "server_log_tail": (run_dir / "server.log").read_text(errors="replace")[-1500:],
}
Path(args.out).write_text(json.dumps(summary, indent=1))
print("done", args.out)
