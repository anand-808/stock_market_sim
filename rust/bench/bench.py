#!/usr/bin/env python3
"""Benchmark harness for the option-selling desk's web server (Python desk or its Rust port).

Standard library only. It starts the server command itself, pinned to one CPU (taskset) to mimic a
1-OCPU Oracle Cloud box, logs in like the browser, then plays N browser tabs that do what
optionselling/ui_static/app.js (+ shell.js) do on the Market page with the practice (synthetic)
market, while sampling the server's CPU time and memory from /proc every second.

What one tab does (app.js / shell.js, Market page, practice market, server background available):
  page load   GET /  /style.css /app.js /shell.js /footprint.js /lightweight-charts.js /charts.js /algo.js
              GET /auth/status, GET /data/notify, GET /data/broker, GET /data/groww?sync=0&segment=FNO,
              GET /data/indices?for=simlab, GET /data/simlab?source_mode=synthetic, GET /data/stream (SSE,
              kept open), GET /data/autorun, POST /data/view {"source": {"mode": "synthetic", "action": "none"}, ...}
  every 4 s   GET /data/autorun?since=<seq>    (followServer in app.js)
              and, when the server's step counter moved, POST /data/view with action "none" (catchUp)

Scenarios (--scenario):
  autorun  (default) the user has switched Auto step on (server pace "fast" = a step every 4 s), as on
           the cloud desk: every tab polls /data/autorun every 4 s and refreshes /data/view after each step.
  step     the page's own Auto-step timer (app.js without a server): every tab POSTs /data/view action
           "step" every 4 s (worst case: every refresh is a new market).
  refresh  every tab POSTs /data/view action "none" every 4 s (no new market: the cached path).
  idle     Auto step off: tabs only poll /data/autorun (and keep the SSE stream open).

Usage: see README.md (run_all.sh runs the three builds one after another). In short:

  python3 rust/bench/bench.py run --tree <python desk tree> --label python \
      --cmd '{python} -m optionselling.cli ui --host {host} --port {port} --db {db} --login-file {login} --no-telegram' \
      --set-login '{python} -m optionselling.cli set-login --username {user} --login-file {login} --password-stdin' \
      --db rust/bench/results/warm.db --tabs 1,3,5 --duration 90 --repeats 2 --out /tmp/py.json

  python3 rust/bench/bench.py report a.json b.json c.json --out combined.md

Placeholders in --cmd / --set-login / --companion: {port} {host} {db} {login} {home} {python} {user}. The server runs with HOME set to a
fresh temp folder (no broker tokens, no Telegram), proxy variables pointed at a dead local port and, where
possible (root or user namespaces), in a private network namespace with only loopback (--isolate-net), so it
cannot reach brokers, Telegram or NSE.
"""
from __future__ import annotations

import argparse
import gzip
import hashlib
import http.client
import json
import os
import platform
import random
import secrets
import shlex
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import zlib
from pathlib import Path

CLK_TCK = os.sysconf("SC_CLK_TCK")
PAGE_KB = os.sysconf("SC_PAGE_SIZE") // 1024
HOST = "127.0.0.1"
DEFAULT_CMD = "{python} -m optionselling.cli ui --host {host} --port {port} --db {db} --login-file {login}"
USERNAME = "bench"
PASSWORD = "bench-password-1234"
STATIC = ["/", "/style.css", "/app.js", "/shell.js", "/footprint.js", "/lightweight-charts.js", "/charts.js",
          "/algo.js"]
POLL_SECONDS = 4.0          # app.js: followServer / Auto step timer
BROWSER_HEADERS = {
    "User-Agent": "Mozilla/5.0 (X11; Linux x86_64) desk-bench/1.0",
    "Accept": "*/*",
    "Accept-Language": "en-IN,en;q=0.9",
    "Connection": "keep-alive",
}
PROXY_VARS = ("http_proxy", "https_proxy", "all_proxy", "ftp_proxy", "no_proxy", "HTTP_PROXY", "HTTPS_PROXY",
              "ALL_PROXY", "FTP_PROXY", "NO_PROXY", "YARN_HTTPS_PROXY", "npm_config_https_proxy",
              "GLOBAL_AGENT_HTTPS_PROXY", "DOCKER_HTTPS_PROXY", "npm_config_noproxy", "GLOBAL_AGENT_NO_PROXY")


def view_body(action: str) -> dict:
    """requestBody(action) from app.js for a fresh tab on the practice market with nothing edited."""
    return {"settings": {}, "templates": {}, "custom": None, "after_days": 1, "risk_limits": {},
            "edge_window_days": 1, "carry_sessions": 1,
            "evaluate": {"key": "short_straddle", "holding": "intraday"},
            "picker": {"rank": False, "suggest": False}, "generator": {"show": False}, "chain_expiry": None,
            "source": {"mode": "synthetic", "action": action}}


# ----------------------------------------------------------------------------------------------- /proc sampling

def _read_stat(pid: int):
    try:
        with open(f"/proc/{pid}/stat", "rb") as f:
            data = f.read().decode()
    except OSError:
        return None
    rest = data[data.rindex(")") + 2:].split()
    # rest[0] = state (field 3); utime = field 14 -> rest[11], stime = 15 -> rest[12], ppid = field 4 -> rest[1]
    return {"ppid": int(rest[1]), "ticks": int(rest[11]) + int(rest[12])}


def _read_status(pid: int) -> dict:
    out = {"rss_kb": 0, "hwm_kb": 0, "threads": 0}
    try:
        with open(f"/proc/{pid}/status") as f:
            for line in f:
                if line.startswith("VmRSS:"):
                    out["rss_kb"] = int(line.split()[1])
                elif line.startswith("VmHWM:"):
                    out["hwm_kb"] = int(line.split()[1])
                elif line.startswith("Threads:"):
                    out["threads"] = int(line.split()[1])
    except OSError:
        pass
    return out


def process_tree(root: int) -> list[int]:
    children: dict[int, list[int]] = {}
    for name in os.listdir("/proc"):
        if name.isdigit():
            st = _read_stat(int(name))
            if st:
                children.setdefault(st["ppid"], []).append(int(name))
    out, todo = [], [root]
    while todo:
        pid = todo.pop()
        out.append(pid)
        todo.extend(children.get(pid, []))
    return out


def tree_snapshot(root: int | None) -> dict:
    """CPU ticks (utime+stime, exited threads included), RSS, peak RSS and threads summed over root and its
    descendants. A taskset or shell wrapper that exec()s keeps the same pid, so root is the server itself."""
    snap = {"ticks": 0, "rss_kb": 0, "hwm_kb": 0, "threads": 0, "procs": 0}
    if root is None:
        return snap
    for pid in process_tree(root):
        st = _read_stat(pid)
        if not st:
            continue
        s = _read_status(pid)
        snap["ticks"] += st["ticks"]
        snap["rss_kb"] += s["rss_kb"]
        snap["hwm_kb"] += s["hwm_kb"]
        snap["threads"] += s["threads"]
        snap["procs"] += 1
    return snap


class Sampler(threading.Thread):
    def __init__(self, t0: float, roots: dict[str, int], every: float = 1.0):
        super().__init__(daemon=True)
        self.t0, self.roots, self.every = t0, roots, every
        self.samples: list[dict] = []
        self.stop_evt = threading.Event()
        self.lock = threading.Lock()

    def take(self) -> dict:
        rec = {"t": round(time.monotonic() - self.t0, 3)}
        for name, pid in self.roots.items():
            rec[name] = tree_snapshot(pid)
        with self.lock:
            self.samples.append(rec)
        return rec

    def run(self):
        while not self.stop_evt.wait(self.every):
            self.take()


# ----------------------------------------------------------------------------------------------- HTTP client

class Recorder:
    def __init__(self, t0: float):
        self.t0 = t0
        self.records: list[dict] = []
        self.lock = threading.Lock()
        self.gzip_probe: dict[str, list[int]] = {}

    def add(self, rec: dict, raw: bytes | None):
        with self.lock:
            self.records.append(rec)
            key = rec["endpoint"]
            probes = self.gzip_probe.setdefault(key, [])
            if raw is not None and len(probes) < 3 and rec["status"] == 200:
                probes.append(len(gzip.compress(raw, compresslevel=5)))


class Client:
    """One browser connection (keep-alive when the server allows it) sharing the tab's cookie jar."""

    def __init__(self, port: int, jar: dict, rec: Recorder, tab: int, accept_encoding: str, timeout: float = 120):
        self.port, self.jar, self.rec, self.tab = port, jar, rec, tab
        self.accept_encoding, self.timeout = accept_encoding, timeout
        self.conn: http.client.HTTPConnection | None = None
        self.phase = "load"

    def close(self):
        if self.conn is not None:
            try:
                self.conn.close()
            except Exception:
                pass
            self.conn = None

    def _headers(self, extra: dict | None) -> dict:
        h = dict(BROWSER_HEADERS)
        if self.accept_encoding:
            h["Accept-Encoding"] = self.accept_encoding
        if self.jar:
            h["Cookie"] = "; ".join(f"{k}={v}" for k, v in self.jar.items())
        h.update(extra or {})
        return h

    def request(self, method: str, path: str, body=None, endpoint: str | None = None, tag: str | None = None):
        data = None
        extra = {"Cache-Control": "no-store"}
        if body is not None:
            data = json.dumps(body).encode()
            extra["Content-Type"] = "application/json"
        headers = self._headers(extra)
        endpoint = endpoint or f"{method} {path.split('?')[0]}"
        for attempt in (0, 1):
            reused = self.conn is not None
            if self.conn is None:
                self.conn = http.client.HTTPConnection(HOST, self.port, timeout=self.timeout)
            start = time.monotonic()
            try:
                self.conn.request(method, path, body=data, headers=headers)
                resp = self.conn.getresponse()
                wire = resp.read()
                first_byte = None
            except (http.client.RemoteDisconnected, BrokenPipeError, ConnectionResetError,
                    http.client.CannotSendRequest, http.client.BadStatusLine) as err:
                self.close()
                if reused and attempt == 0:
                    continue          # the server closed a kept connection: reconnect once, like a browser
                self.rec.add({"t": round(start - self.rec.t0, 3), "tab": self.tab, "phase": self.phase,
                              "endpoint": endpoint, "status": 0, "error": f"{type(err).__name__}: {err}",
                              "latency": time.monotonic() - start}, None)
                return 0, {}, b""
            except (OSError, http.client.HTTPException) as err:
                self.close()
                self.rec.add({"t": round(start - self.rec.t0, 3), "tab": self.tab, "phase": self.phase,
                              "endpoint": endpoint, "status": 0, "error": f"{type(err).__name__}: {err}",
                              "latency": time.monotonic() - start}, None)
                return 0, {}, b""
            latency = time.monotonic() - start
            hdrs = {k.lower(): v for k, v in resp.getheaders()}
            for cookie in resp.headers.get_all("Set-Cookie") or []:
                pair = cookie.split(";", 1)[0]
                name, _, value = pair.partition("=")
                if value:
                    self.jar[name.strip()] = value.strip()
                else:
                    self.jar.pop(name.strip(), None)
            enc = hdrs.get("content-encoding", "").lower()
            raw = wire
            try:
                if enc == "gzip":
                    raw = gzip.decompress(wire)
                elif enc == "deflate":
                    raw = zlib.decompress(wire)
                elif enc:
                    raw = None          # e.g. br/zstd: sizes on the wire only
            except Exception:
                raw = None
            if resp.will_close:
                self.close()
            self.rec.add({"t": round(start - self.rec.t0, 3), "tab": self.tab, "phase": self.phase,
                          "endpoint": endpoint, "status": resp.status, "latency": latency, "wire": len(wire),
                          "raw": len(raw) if raw is not None else None, "encoding": enc or None,
                          "reused": reused, "tag": tag}, raw)
            return resp.status, hdrs, raw if raw is not None else wire
        return 0, {}, b""


class SSEReader(threading.Thread):
    """EventSource("/data/stream"): one kept-open connection per tab, read until stopped."""

    def __init__(self, port: int, jar: dict, accept_encoding: str):
        super().__init__(daemon=True)
        self.port, self.jar = port, jar
        self.events = 0
        self.bytes = 0
        self.connects = 0
        self.errors: list[str] = []
        self.stop_evt = threading.Event()
        self.sock = None

    def stop(self):
        self.stop_evt.set()
        s = self.sock
        if s is not None:
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    def run(self):
        while not self.stop_evt.is_set():
            conn = http.client.HTTPConnection(HOST, self.port, timeout=30)
            try:
                h = dict(BROWSER_HEADERS)
                h["Accept"] = "text/event-stream"
                h["Cache-Control"] = "no-cache"
                if self.jar:
                    h["Cookie"] = "; ".join(f"{k}={v}" for k, v in self.jar.items())
                conn.request("GET", "/data/stream", headers=h)
                self.sock = conn.sock
                resp = conn.getresponse()
                self.connects += 1
                if resp.status != 200:
                    self.errors.append(f"status {resp.status}")
                    resp.read()
                    self.stop_evt.wait(3.0)        # EventSource retry delay
                    continue
                while not self.stop_evt.is_set():
                    line = resp.readline()
                    if not line:
                        break
                    self.bytes += len(line)
                    if line.startswith(b"data:"):
                        self.events += 1
            except Exception as err:
                if not self.stop_evt.is_set():
                    self.errors.append(f"{type(err).__name__}: {err}")
                    self.stop_evt.wait(3.0)
            finally:
                try:
                    conn.close()
                except Exception:
                    pass


# ----------------------------------------------------------------------------------------------- one tab

class StepLedger:
    """Which view request is the first one after a server step (slow path) and which are repeats."""

    def __init__(self):
        self.lock = threading.Lock()
        self.seen: set = set()

    def tag(self, steps) -> str:
        with self.lock:
            if steps in self.seen:
                return "repeat"
            self.seen.add(steps)
            return "after_step"


class Tab(threading.Thread):
    def __init__(self, idx: int, port: int, jar: dict, rec: Recorder, scenario: str, start_at: float,
                 end_at: float, accept_encoding: str, ledger: StepLedger, page_load: bool = True):
        super().__init__(daemon=True)
        self.idx, self.port, self.scenario = idx, port, scenario
        self.start_at, self.end_at = start_at, end_at
        self.client = Client(port, jar, rec, idx, accept_encoding)
        self.sse = SSEReader(port, jar, accept_encoding)
        self.ledger = ledger
        self.page_load = page_load
        self.errors: list[str] = []

    def view(self, action: str, tag: str | None = None):
        return self.client.request("POST", "/data/view", view_body(action), endpoint=f"POST /data/view[{action}]",
                                   tag=tag)

    def autorun(self, since):
        path = "/data/autorun" + (f"?since={since}" if since is not None else "")
        status, _, raw = self.client.request("GET", path)
        if status != 200:
            return None
        try:
            return json.loads(raw)
        except ValueError:
            return None

    def run(self):
        delay = self.start_at - time.monotonic()
        if delay > 0:
            time.sleep(delay)
        c = self.client
        seq = None
        steps = None
        if self.page_load:
            c.phase = "page_load"
            for path in STATIC:
                c.request("GET", path, endpoint="GET static" if path != "/" else "GET /")
            c.request("GET", "/auth/status")
            c.request("GET", "/data/notify")
            c.request("GET", "/data/broker")
            c.request("GET", "/data/groww?sync=0&segment=FNO")
            c.request("GET", "/data/indices?for=simlab")
            c.request("GET", "/data/simlab?source_mode=synthetic")
            self.sse.start()
            st = self.autorun(None)
            if st:
                seq, steps = st.get("seq"), st.get("steps")
            self.view("none", tag=self.ledger.tag(steps) if st else None)
        else:
            self.sse.start()
        c.phase = "poll"
        next_at = time.monotonic() + POLL_SECONDS
        while True:
            now = time.monotonic()
            if next_at >= self.end_at:
                break
            if next_at > now:
                time.sleep(next_at - now)
            next_at += POLL_SECONDS
            if self.scenario == "step":
                self.view("step")
            elif self.scenario == "refresh":
                self.view("none")
            else:                                     # autorun / idle: followServer() in app.js
                before = steps
                st = self.autorun(seq)
                if st:
                    seq, steps = st.get("seq", seq), st.get("steps")
                    if st.get("available") and steps != before:
                        self.view("none", tag=self.ledger.tag(steps))
        self.sse.stop()
        self.client.close()


# ----------------------------------------------------------------------------------------------- server control

def free_port() -> int:
    s = socket.socket()
    s.bind((HOST, 0))
    port = s.getsockname()[1]
    s.close()
    return port


def make_login(path: Path, iterations: int = 600_000) -> None:
    """The desk's login file format (optionselling/desk_login.py): pbkdf2_sha256$iterations$salt$hash."""
    salt = secrets.token_bytes(16)
    digest = hashlib.pbkdf2_hmac("sha256", PASSWORD.encode(), salt, iterations)
    path.write_text(json.dumps({"username": USERNAME,
                                "password_hash": f"pbkdf2_sha256${iterations}${salt.hex()}${digest.hex()}"}, indent=2))
    path.chmod(0o600)


def server_env(home: Path, extra: list[str]) -> dict:
    env = {k: v for k, v in os.environ.items()
           if k not in PROXY_VARS and not k.startswith(("OPTIONSELLING_", "TELEGRAM", "INDSTOCKS", "GROWW"))}
    dead = "http://127.0.0.1:9"     # anything that honours proxy variables fails at once instead of going out
    for k in ("http_proxy", "https_proxy", "all_proxy", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"):
        env[k] = dead
    env["no_proxy"] = env["NO_PROXY"] = "127.0.0.1,localhost"
    env.update(HOME=str(home), TZ="Asia/Kolkata", PYTHONUNBUFFERED="1", OPTIONSELLING_SECURE_COOKIE="1")
    for kv in extra:
        k, _, v = kv.partition("=")
        env[k] = v
    return env


class Server:
    def __init__(self, args, run_dir: Path):
        self.args, self.run_dir = args, run_dir
        self.port = free_port()
        self.home = run_dir / "home"
        self.home.mkdir(parents=True, exist_ok=True)
        self.db = run_dir / "desk.db"
        if args.db:
            shutil.copy2(args.db, self.db)
        self.login = run_dir / "desk_login.json"
        self.fmt = {"port": self.port, "host": HOST, "db": str(self.db), "login": str(self.login),
                    "home": str(self.home), "python": shlex.quote(sys.executable), "user": USERNAME}
        self.env = server_env(self.home, args.env or [])
        if args.tree:
            self.env["PYTHONPATH"] = str(Path(args.tree).resolve())
        if not args.no_login:
            if args.login_file:
                shutil.copy2(args.login_file, self.login)
            elif args.set_login:
                # The server's own `set-login --password-stdin`, so the login file is exactly what it writes.
                done = subprocess.run(shlex.split(args.set_login.format(**self.fmt)), input=PASSWORD + "\n",
                                      text=True, capture_output=True, cwd=args.cwd or args.tree or None, env=self.env,
                                      timeout=120)
                if done.returncode != 0 or not self.login.exists():
                    raise RuntimeError(f"set-login failed ({done.returncode}): {done.stdout[-300:]} {done.stderr[-300:]}")
            else:
                make_login(self.login, args.login_iterations)
        self.proc: subprocess.Popen | None = None
        self.companions: list[subprocess.Popen] = []
        self.log = open(run_dir / "server.log", "wb")

    def _argv(self, template: str) -> list[str]:
        argv = shlex.split(template.format(**self.fmt))
        if self.args.cpu is not None and shutil.which("taskset"):
            argv = ["taskset", "-c", str(self.args.cpu)] + argv
        return argv

    def start(self) -> float:
        cwd = self.args.cwd or self.args.tree or None
        t0 = time.monotonic()
        self.proc = subprocess.Popen(self._argv(self.args.cmd), cwd=cwd, env=self.env, stdout=self.log,
                                     stderr=subprocess.STDOUT, start_new_session=True)
        for tmpl in self.args.companion or []:
            self.companions.append(subprocess.Popen(self._argv(tmpl), cwd=cwd, env=self.env, stdout=self.log,
                                                    stderr=subprocess.STDOUT, start_new_session=True))
        return t0

    def alive(self) -> bool:
        return self.proc is not None and self.proc.poll() is None

    def stop(self, grace: float = 10.0) -> dict:
        """SIGTERM (as systemd would), then SIGKILL after `grace` seconds. Returns how the server went."""
        t = time.monotonic()
        for p in [self.proc] + self.companions:
            if p is not None and p.poll() is None:
                try:
                    os.killpg(p.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
        deadline = time.monotonic() + grace
        killed = False
        for p in [self.proc] + self.companions:
            if p is None:
                continue
            try:
                p.wait(max(0.1, deadline - time.monotonic()))
            except subprocess.TimeoutExpired:
                killed = True
                try:
                    os.killpg(p.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                p.wait()
        self.log.close()
        return {"stop_s": time.monotonic() - t, "needed_sigkill": killed,
                "exit_code": self.proc.returncode if self.proc else None}

    def log_tail(self, n: int = 40) -> str:
        try:
            return "\n".join((self.run_dir / "server.log").read_text(errors="replace").splitlines()[-n:])
        except OSError:
            return ""


# ----------------------------------------------------------------------------------------------- statistics

def pct(values: list[float], q: float) -> float | None:
    if not values:
        return None
    v = sorted(values)
    k = (len(v) - 1) * q
    lo, hi = int(k), min(int(k) + 1, len(v) - 1)
    return v[lo] + (v[hi] - v[lo]) * (k - lo)


def lat_summary(recs: list[dict]) -> dict:
    ok = [r for r in recs if r["status"] == 200]
    lat = [r["latency"] * 1000 for r in ok]
    wire = [r["wire"] for r in ok]
    raw = [r["raw"] for r in ok if r.get("raw") is not None]
    out = {"count": len(recs), "ok": len(ok), "errors": len(recs) - len(ok),
           "p50_ms": pct(lat, 0.5), "p95_ms": pct(lat, 0.95), "max_ms": max(lat) if lat else None,
           "mean_ms": statistics.fmean(lat) if lat else None,
           "wire_bytes_mean": statistics.fmean(wire) if wire else None,
           "raw_bytes_mean": statistics.fmean(raw) if raw else None,
           "encodings": sorted({r.get("encoding") or "identity" for r in ok}),
           "reused_conn_pct": (100.0 * sum(1 for r in ok if r.get("reused")) / len(ok)) if ok else None}
    errs = sorted({r.get("error") or f"status {r['status']}" for r in recs if r["status"] != 200})
    if errs:
        out["error_kinds"] = errs[:5]
    return out


def r3(x):
    return None if x is None else round(x, 3)


def roundish(obj):
    if isinstance(obj, float):
        return round(obj, 3)
    if isinstance(obj, dict):
        return {k: roundish(v) for k, v in obj.items()}
    if isinstance(obj, list):
        return [roundish(v) for v in obj]
    return obj


def cpu_ms(a: dict, b: dict, key: str = "server") -> float:
    return (b[key]["ticks"] - a[key]["ticks"]) * 1000.0 / CLK_TCK


# ----------------------------------------------------------------------------------------------- one run

def wait_up(port: int, server: Server, timeout: float) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if not server.alive():
            return False
        try:
            c = http.client.HTTPConnection(HOST, port, timeout=5)
            c.request("GET", "/auth/status", headers=BROWSER_HEADERS)
            r = c.getresponse()
            r.read()
            c.close()
            if r.status == 200:
                return True
        except OSError:
            pass
        time.sleep(0.05)
    return False


def tight_loop(port: int, jar: dict, rec: Recorder, sampler: Sampler, action: str, seconds: float,
               accept_encoding: str) -> dict:
    c = Client(port, jar, rec, 0, accept_encoding)
    c.phase = f"tight_{action}"
    a = sampler.take()
    t_start = time.monotonic()
    n = ok = 0
    while time.monotonic() - t_start < seconds:
        status, _, _ = c.request("POST", "/data/view", view_body(action), endpoint=f"POST /data/view[{action}]")
        n += 1
        ok += status == 200
    elapsed = time.monotonic() - t_start
    b = sampler.take()
    c.close()
    cpu = cpu_ms(a, b)
    recs = [r for r in rec.records if r["phase"] == c.phase]
    return {"action": action, "seconds": elapsed, "requests": n, "ok": ok, "views_per_s": ok / elapsed if elapsed else None,
            "cpu_ms": cpu, "cpu_ms_per_view": cpu / ok if ok else None, "cpu_pct": 100 * cpu / (elapsed * 1000),
            "latency": lat_summary(recs)}


def one_run(args, tabs: int, rep: int, base_dir: Path) -> dict:
    run_dir = Path(tempfile.mkdtemp(prefix=f"run-t{tabs}-r{rep}-", dir=base_dir))
    server = Server(args, run_dir)
    jar: dict = {}
    t0 = server.start()
    roots = {"server": server.proc.pid}
    for i, p in enumerate(server.companions):
        roots[f"companion{i}"] = p.pid
    rec = Recorder(t0)
    sampler = Sampler(t0, roots, args.sample_every)
    sampler.start()
    out: dict = {"tabs": tabs, "repeat": rep, "scenario": args.scenario, "port": server.port}
    try:
        if not wait_up(server.port, server, args.startup_timeout):
            raise RuntimeError("server did not answer /auth/status:\n" + server.log_tail())
        t_listen = time.monotonic() - t0
        c = Client(server.port, jar, rec, 0, args.accept_encoding)
        c.phase = "startup"
        login_ms = None
        if not args.no_login:
            ts = time.monotonic()
            status, _, raw = c.request("POST", "/auth/login", {"username": USERNAME, "password": PASSWORD})
            login_ms = (time.monotonic() - ts) * 1000
            if status != 200:
                raise RuntimeError(f"login failed: {status} {raw[:200]!r}")
        status, _, _ = c.request("GET", "/", endpoint="GET /")
        if status != 200:
            raise RuntimeError(f"GET / answered {status}")
        ts = time.monotonic()
        before_view = sampler.take()
        status, _, raw = c.request("POST", "/data/view", view_body("none"), endpoint="POST /data/view[none]",
                                   tag="cold")
        cold_ms = (time.monotonic() - ts) * 1000
        if status != 200:
            raise RuntimeError(f"first /data/view answered {status}: {raw[:300]!r}\n" + server.log_tail())
        t_first_view = time.monotonic() - t0
        at_view = sampler.take()
        out["startup"] = {
            "listen_s": t_listen, "first_view_s": t_first_view, "login_ms": login_ms, "cold_view_ms": cold_ms,
            "cold_view_cpu_ms": cpu_ms(before_view, at_view),
            "cpu_ms_to_first_view": at_view["server"]["ticks"] * 1000.0 / CLK_TCK,
            "rss_mb_at_first_view": at_view["server"]["rss_kb"] / 1024,
            "hwm_mb_at_first_view": at_view["server"]["hwm_kb"] / 1024,
            "threads_at_first_view": at_view["server"]["threads"],
            "procs": at_view["server"]["procs"],
        }
        c.close()

        # Settle: let one-time startup work finish (Rust: a background pass of ~30 s; Python on a fresh database:
        # the track-record replay), so the load numbers are the steady state of a desk that has been up a while.
        # Done when the server used under --settle-pct of a core over 5 s, or after --settle-max seconds.
        s0 = sampler.take()
        prev = s0
        while args.settle_max > 0 and prev["t"] - s0["t"] < args.settle_max:
            time.sleep(5.0)
            cur = sampler.take()
            pct_now = 100 * cpu_ms(prev, cur) / ((cur["t"] - prev["t"]) * 1000)
            prev = cur
            if pct_now < args.settle_pct:
                break
            if not server.alive():
                raise RuntimeError("server exited while settling:\n" + server.log_tail())
        out["settle"] = {"seconds": prev["t"] - s0["t"], "cpu_ms": cpu_ms(s0, prev),
                         "rss_mb": prev["server"]["rss_kb"] / 1024,
                         "settled": args.settle_max <= 0 or prev["t"] - s0["t"] < args.settle_max}

        # Idle baseline: the server alone, logged in, no tab open, auto step off.
        a = sampler.take()
        time.sleep(args.idle)
        b = sampler.take()
        out["idle"] = {"seconds": b["t"] - a["t"], "cpu_ms": cpu_ms(a, b),
                       "cpu_pct": 100 * cpu_ms(a, b) / ((b["t"] - a["t"]) * 1000),
                       "rss_mb": b["server"]["rss_kb"] / 1024}

        # Scenario switch, as the user would have done it once on the page.
        c = Client(server.port, jar, rec, 0, args.accept_encoding)
        c.phase = "setup"
        if args.scenario == "autorun":
            status, _, raw = c.request("POST", "/data/autorun", {"on": True, "pace": "fast"})
            out["autorun_on"] = status == 200
            if status != 200:
                out["autorun_error"] = raw[:300].decode(errors="replace")
        c.close()

        # The tabs.
        ledger = StepLedger()
        ledger.tag(None)
        load_start = time.monotonic()
        load_end = load_start + args.duration
        a = sampler.take()
        tab_threads = [Tab(i + 1, server.port, jar, rec, args.scenario,
                           load_start + (i * POLL_SECONDS / tabs if args.stagger else 0.0), load_end,
                           args.accept_encoding, ledger) for i in range(tabs)]
        for t in tab_threads:
            t.start()
        while time.monotonic() < load_end:
            time.sleep(0.2)
            if not server.alive():
                raise RuntimeError("server exited during the load:\n" + server.log_tail())
        for t in tab_threads:
            t.join(60)
        b = sampler.take()
        elapsed = b["t"] - a["t"]
        win = [r for r in rec.records if r["phase"] in ("page_load", "poll") and r["t"] >= a["t"] - 0.01]
        views = [r for r in win if r["endpoint"].startswith("POST /data/view") and r["status"] == 200]
        load_cpu = cpu_ms(a, b)
        idle_rate = out["idle"]["cpu_ms"] / out["idle"]["seconds"] if out["idle"]["seconds"] else 0.0
        samples = [s for s in sampler.samples if a["t"] <= s["t"] <= b["t"]]
        late = [s["server"]["rss_kb"] / 1024 for s in samples if s["t"] >= a["t"] + elapsed / 2]
        endpoints = {}
        for r in win:
            endpoints.setdefault(r["endpoint"], []).append(r)
        view_tags = {}
        for r in views:
            view_tags.setdefault(r.get("tag") or "untagged", []).append(r)
        out["load"] = {
            "seconds": elapsed, "requests": len(win), "views": len(views),
            "views_per_min": 60 * len(views) / elapsed if elapsed else None,
            "cpu_ms": load_cpu, "cpu_pct": 100 * load_cpu / (elapsed * 1000),
            "cpu_ms_per_view": load_cpu / len(views) if views else None,
            "cpu_ms_per_view_net_of_idle": (load_cpu - idle_rate * elapsed) / len(views) if views else None,
            "rss_mb_steady": statistics.median(late) if late else None,
            "rss_mb_max_sampled": max((s["server"]["rss_kb"] for s in samples), default=0) / 1024,
            "hwm_mb": b["server"]["hwm_kb"] / 1024,
            "threads_max": max((s["server"]["threads"] for s in samples), default=0),
            "view_latency": lat_summary(views),
            "view_latency_by_kind": {k: lat_summary(v) for k, v in view_tags.items()},
            "endpoints": {k: lat_summary(v) for k, v in sorted(endpoints.items())},
            "sse": [{"tab": t.idx, "events": t.sse.events, "bytes": t.sse.bytes, "connects": t.sse.connects,
                     "errors": t.sse.errors[:3]} for t in tab_threads],
        }
        for name in roots:
            if name != "server":
                out["load"][name] = {"cpu_ms": cpu_ms(a, b, name), "rss_mb": b[name]["rss_kb"] / 1024}
        out["load"]["cpu_ms_per_view_incl_companions"] = (
            (load_cpu + sum(cpu_ms(a, b, n) for n in roots if n != "server")) / len(views) if views and len(roots) > 1 else None)

        # Throughput: one tab, no sleep, on a market that is not stepping.
        if tabs in args.tight_tabs and args.tight > 0:
            c = Client(server.port, jar, rec, 0, args.accept_encoding)
            c.phase = "setup"
            if args.scenario == "autorun":
                c.request("POST", "/data/autorun", {"on": False})
            c.close()
            time.sleep(1.0)
            out["tight"] = [tight_loop(server.port, jar, rec, sampler, action, args.tight, args.accept_encoding)
                            for action in ("none", "step")]
        end = sampler.take()
        out["peak"] = {"hwm_mb": max(s["server"]["hwm_kb"] for s in sampler.samples) / 1024,
                       "rss_mb_max_sampled": max(s["server"]["rss_kb"] for s in sampler.samples) / 1024,
                       "threads_max": max(s["server"]["threads"] for s in sampler.samples),
                       "total_cpu_s": end["server"]["ticks"] / CLK_TCK, "wall_s": end["t"]}
        gz = {}
        for k, v in rec.gzip_probe.items():
            if v:
                gz[k] = statistics.fmean(v)
        out["gzip5_bytes_mean"] = gz
        out["ok"] = True
    except Exception as err:
        out["ok"] = False
        out["error"] = f"{type(err).__name__}: {err}"
    finally:
        sampler.stop_evt.set()
        out["stop"] = server.stop()
        out["server_log_tail"] = server.log_tail(15)
        if args.keep:
            out["run_dir"] = str(run_dir)
        else:
            shutil.rmtree(run_dir, ignore_errors=True)
        if args.samples:
            out["samples"] = sampler.samples
    return roundish(out)


def prepare_db(args, base_dir: Path) -> dict:
    """Start the server once on a fresh database and let its one-time background work finish (the Python desk
    replays a year of forecasts for the track record on a new database), then stop it and keep the database.
    Later runs start from copies of it, like a desk that restarts on its existing data every day. Done when
    GET /data/track_record says the replay is done, or, for a server without that, when the server's CPU stays
    under --prepare-idle-pct over 15 s."""
    run_dir = Path(tempfile.mkdtemp(prefix="prepare-", dir=base_dir))
    saved_db = args.db
    args.db = None
    server = Server(args, run_dir)
    args.db = saved_db
    t0 = server.start()
    info: dict = {"ok": False}
    try:
        if not wait_up(server.port, server, args.startup_timeout):
            raise RuntimeError("server did not answer:\n" + server.log_tail())
        jar: dict = {}
        rec = Recorder(t0)
        c = Client(server.port, jar, rec, 0, args.accept_encoding)
        if not args.no_login:
            c.request("POST", "/auth/login", {"username": USERNAME, "password": PASSWORD})
        info["listen_s"] = time.monotonic() - t0
        ts = time.monotonic()
        status, _, _ = c.request("POST", "/data/view", view_body("none"))
        info["first_view_s"] = time.monotonic() - t0
        info["cold_view_ms"] = (time.monotonic() - ts) * 1000
        info["first_view_status"] = status
        snap = tree_snapshot(server.proc.pid)
        info["rss_mb_at_first_view"] = snap["rss_kb"] / 1024
        info["cpu_s_to_first_view"] = snap["ticks"] / CLK_TCK
        peak_rss = snap["rss_kb"]
        deadline = time.monotonic() + args.prepare_timeout
        last = tree_snapshot(server.proc.pid)
        last_t = time.monotonic()
        quiet = 0
        while time.monotonic() < deadline:
            time.sleep(5)
            if not server.alive():
                raise RuntimeError("server exited while preparing:\n" + server.log_tail())
            status, _, raw = c.request("GET", "/data/track_record")
            state = None
            if status == 200:
                try:
                    state = (json.loads(raw).get("replay") or {}).get("state")
                except ValueError:
                    state = None
            now = tree_snapshot(server.proc.pid)
            peak_rss = max(peak_rss, now["rss_kb"])
            now_t = time.monotonic()
            busy = 100 * (now["ticks"] - last["ticks"]) * 1000 / CLK_TCK / ((now_t - last_t) * 1000)
            last, last_t = now, now_t
            info["replay_state"] = state
            if state in ("done", "failed"):
                break
            if state != "running":            # no replay (Rust port) or not started: wait for the CPU to go quiet
                quiet = quiet + 1 if busy < args.prepare_idle_pct else 0
                if quiet >= 3:
                    break
        c.close()
        info["seconds"] = time.monotonic() - t0
        end = tree_snapshot(server.proc.pid)
        info["cpu_s"] = end["ticks"] / CLK_TCK
        info["rss_mb_end"] = end["rss_kb"] / 1024
        info["rss_mb_max_sampled"] = max(peak_rss, end["rss_kb"]) / 1024
        info["hwm_mb"] = end["hwm_kb"] / 1024
        info["ok"] = True
    finally:
        info["stop"] = server.stop()
        info["log_tail"] = server.log_tail(10)
    if info["ok"]:
        keep = Path(args.save_prepared) if args.save_prepared else base_dir / "warm.db"
        keep.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(run_dir / "desk.db", keep)
        info["db"] = str(keep)
        info["db_mb"] = keep.stat().st_size / 1e6
    shutil.rmtree(run_dir, ignore_errors=True)
    return roundish(info)


# ----------------------------------------------------------------------------------------------- machine info

def machine() -> dict:
    model = None
    try:
        for line in open("/proc/cpuinfo"):
            if line.startswith(("model name", "Model")):
                model = line.split(":", 1)[1].strip()
                break
    except OSError:
        pass
    mem = None
    try:
        for line in open("/proc/meminfo"):
            if line.startswith("MemTotal"):
                mem = round(int(line.split()[1]) / 1024)
    except OSError:
        pass
    return {"cpu_model": model, "cpus": os.cpu_count(), "mem_mb": mem, "kernel": platform.release(),
            "arch": platform.machine(), "harness_python": platform.python_version(), "clk_tck": CLK_TCK}


def git_rev(path: str | None) -> str | None:
    if not path:
        return None
    try:
        return subprocess.run(["git", "-C", path, "rev-parse", "HEAD"], capture_output=True, text=True,
                              timeout=10).stdout.strip() or None
    except Exception:
        return None


def summarise(runs: list[dict]) -> dict:
    by_tabs: dict[int, list[dict]] = {}
    for r in runs:
        if r.get("ok"):
            by_tabs.setdefault(r["tabs"], []).append(r)

    def mean(vals):
        vals = [v for v in vals if v is not None]
        return statistics.fmean(vals) if vals else None

    out = {}
    for tabs, rs in sorted(by_tabs.items()):
        L = [r["load"] for r in rs]
        S = [r["startup"] for r in rs]
        s = {"repeats": len(rs),
             "views": mean([l["views"] for l in L]),
             "cpu_ms_per_view": mean([l["cpu_ms_per_view"] for l in L]),
             "cpu_ms_per_view_each": [l["cpu_ms_per_view"] for l in L],
             "cpu_ms_per_view_net_of_idle": mean([l["cpu_ms_per_view_net_of_idle"] for l in L]),
             "cpu_pct": mean([l["cpu_pct"] for l in L]),
             "cpu_pct_each": [l["cpu_pct"] for l in L],
             "idle_cpu_pct": mean([r["idle"]["cpu_pct"] for r in rs]),
             "view_p50_ms": mean([l["view_latency"]["p50_ms"] for l in L]),
             "view_p95_ms": mean([l["view_latency"]["p95_ms"] for l in L]),
             "view_max_ms": max([l["view_latency"]["max_ms"] or 0 for l in L]),
             "view_after_step_p50_ms": mean([l["view_latency_by_kind"].get("after_step", {}).get("p50_ms") for l in L]),
             "view_repeat_p50_ms": mean([l["view_latency_by_kind"].get("repeat", {}).get("p50_ms") for l in L]),
             "view_wire_kb": mean([(l["view_latency"]["wire_bytes_mean"] or 0) / 1024 for l in L]),
             "view_raw_kb": mean([(l["view_latency"]["raw_bytes_mean"] or 0) / 1024 for l in L]),
             "rss_mb_steady": mean([l["rss_mb_steady"] for l in L]),
             "hwm_mb_peak": max(r["peak"]["hwm_mb"] for r in rs),
             "threads_max": max(r["peak"]["threads_max"] for r in rs),
             "startup_s": mean([x["first_view_s"] for x in S]),
             "listen_s": mean([x["listen_s"] for x in S]),
             "cold_view_ms": mean([x["cold_view_ms"] for x in S]),
             "cold_view_cpu_ms": mean([x["cold_view_cpu_ms"] for x in S]),
             "rss_mb_at_first_view": mean([x["rss_mb_at_first_view"] for x in S]),
             "login_ms": mean([x["login_ms"] for x in S]),
             "settle_s": mean([r.get("settle", {}).get("seconds") for r in rs]),
             "settle_cpu_ms": mean([r.get("settle", {}).get("cpu_ms") for r in rs]),
             "stop_s": mean([r.get("stop", {}).get("stop_s") for r in rs]),
             "needed_sigkill": sum(1 for r in rs if r.get("stop", {}).get("needed_sigkill")),
             "failed_requests": sum(l["requests"] - sum(e["ok"] for e in l["endpoints"].values()) for l in L),
             "sse_events": mean([sum(x["events"] for x in l["sse"]) for l in L]),
             "sse_errors": sum(len(x["errors"]) for l in L for x in l["sse"])}
        tights = [t for r in rs for t in r.get("tight", [])]
        for action in ("none", "step"):
            ts = [t for t in tights if t["action"] == action]
            if ts:
                s[f"tight_{action}_views_per_s"] = mean([t["views_per_s"] for t in ts])
                s[f"tight_{action}_cpu_ms_per_view"] = mean([t["cpu_ms_per_view"] for t in ts])
                s[f"tight_{action}_p50_ms"] = mean([t["latency"]["p50_ms"] for t in ts])
        out[str(tabs)] = roundish(s)
    return out


# ----------------------------------------------------------------------------------------------- markdown

def fmt(v, d=1):
    if v is None:
        return "–"
    if isinstance(v, (int,)) and not isinstance(v, bool):
        return str(v)
    return f"{v:,.{d}f}"


def comparison(results: list[dict]) -> list[str]:
    """One table: a row per metric, a column per server (means over repeats; 'a / b / c' = 1 / 3 / 5 tabs)."""
    labels = [r["meta"]["label"] for r in results]

    def by_tabs(r, key, d=0):
        tabs = sorted(r["summary"], key=int)
        return " / ".join(fmt(r["summary"][t].get(key), d) for t in tabs) if tabs else "–"

    def over_runs(r, key, agg=statistics.fmean, d=1):
        vals = [s.get(key) for s in r["summary"].values() if s.get(key) is not None]
        return fmt(agg(vals), d) if vals else "–"

    def tight(r, key, d=1):
        vals = [s.get(key) for s in r["summary"].values() if s.get(key) is not None]
        return fmt(statistics.fmean(vals), d) if vals else "–"

    def prep(r, key, d=1):
        p = r["meta"].get("prepare") or {}
        return fmt(p.get(key), d) if p.get(key) is not None else "–"

    tabs_txt = "/".join(sorted({t for r in results for t in r["summary"]}, key=int))
    rows = [
        ("Startup s (process start → first /data/view OK)", lambda r: over_runs(r, "startup_s", d=2)),
        ("Listening s (first /auth/status OK)", lambda r: over_runs(r, "listen_s", d=2)),
        ("Cold first view ms", lambda r: over_runs(r, "cold_view_ms", d=0)),
        ("RSS after start MB (at first view)", lambda r: over_runs(r, "rss_mb_at_first_view", d=0)),
        (f"Steady RSS MB, {tabs_txt} tabs", lambda r: by_tabs(r, "rss_mb_steady")),
        ("Peak RSS MB (VmHWM, all runs incl. tight loop)", lambda r: over_runs(r, "hwm_mb_peak", agg=max, d=0)),
        ("Idle CPU % (logged in, no tab, auto step off)", lambda r: over_runs(r, "idle_cpu_pct")),
        (f"CPU-ms per view refresh, {tabs_txt} tabs (all server CPU ÷ views)", lambda r: by_tabs(r, "cpu_ms_per_view")),
        (f"  same, net of idle CPU", lambda r: by_tabs(r, "cpu_ms_per_view_net_of_idle")),
        (f"Avg CPU % (of one core), {tabs_txt} tabs", lambda r: by_tabs(r, "cpu_pct", 1)),
        (f"View latency p50 ms, {tabs_txt} tabs", lambda r: by_tabs(r, "view_p50_ms")),
        (f"View latency p95 ms, {tabs_txt} tabs", lambda r: by_tabs(r, "view_p95_ms")),
        ("View response KB gzip on the wire / raw JSON", lambda r: over_runs(r, "view_wire_kb", d=0) + " / "
                                                                   + over_runs(r, "view_raw_kb", d=0)),
        ("Max views/s, one tab tight loop, no step (cached market)", lambda r: tight(r, "tight_none_views_per_s", 2)),
        ("  CPU-ms per view in that loop", lambda r: tight(r, "tight_none_cpu_ms_per_view", 0)),
        ("Max views/s, one tab tight loop, step each view (new market)", lambda r: tight(r, "tight_step_views_per_s", 2)),
        ("  CPU-ms per view in that loop", lambda r: tight(r, "tight_step_cpu_ms_per_view", 0)),
        ("Startup work after first view: s until quiet / CPU-ms", lambda r: over_runs(r, "settle_s", d=0) + " / "
                                                                         + over_runs(r, "settle_cpu_ms", d=0)),
        ("Failed requests (all runs) / SSE errors", lambda r: over_runs(r, "failed_requests", agg=sum, d=0) + " / "
                                                    + over_runs(r, "sse_errors", agg=sum, d=0)),
        ("Stop on SIGTERM s (runs needing SIGKILL after 10 s)",
         lambda r: over_runs(r, "stop_s", d=1) + f" ({sum(s.get('needed_sigkill', 0) for s in r['summary'].values())} of "
                   f"{sum(s['repeats'] for s in r['summary'].values())})"),
        ("Fresh empty database: first view s", lambda r: prep(r, "first_view_s", 2)),
        ("Fresh empty database: one-time background work s / CPU-s", lambda r: prep(r, "seconds", 0) + " / "
                                                                             + prep(r, "cpu_s", 0)),
    ]
    out = ["| metric | " + " | ".join(labels) + " |", "|---|" + "---|" * len(labels)]
    for name, f in rows:
        out.append(f"| {name} | " + " | ".join(f(r) for r in results) + " |")
    return out


def markdown(results: list[dict]) -> str:
    lines = ["# Desk server benchmark", "", "## Comparison", ""] + comparison(results) + [""]
    metas = {json.dumps(r["meta"]["machine"], sort_keys=True): r["meta"]["machine"] for r in results}
    for m in metas.values():
        lines.append(f"Machine: {m['cpu_model']} · {m['cpus']} CPUs · {m['mem_mb']} MB · {m['arch']} · "
                     f"kernel {m['kernel']} · server pinned to one CPU with taskset")
    lines.append("")
    for r in results:
        p = r["meta"]["params"]
        lines.append(f"- **{r['meta']['label']}**: `{r['meta']['cmd']}` (rev {(r['meta'].get('git_rev') or '?')[:10]}), "
                     f"scenario {p['scenario']}, {p['duration']:g} s per run, {p['repeats']} repeats, "
                     f"idle baseline {p['idle']:g} s, database {r['meta'].get('db', 'fresh')}, Accept-Encoding `{p['accept_encoding']}`"
                     + (f", one-time preparation {r['meta']['prepare']['seconds']:.0f} s / {r['meta']['prepare']['cpu_s']:.0f} CPU-s"
                        if r["meta"].get("prepare") else ""))
    lines += ["", "## Steady polling (N tabs, mean of repeats)", "",
              "| build | tabs | views | CPU-ms/view | (each run) | CPU % | idle CPU % | view p50 / p95 / max ms | "
              "after-step p50 | repeat p50 | view KB wire / raw | RSS steady MB | peak RSS (HWM) MB | threads |",
              "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for r in results:
        for tabs, s in r["summary"].items():
            each = " / ".join(fmt(x, 0) for x in s["cpu_ms_per_view_each"])
            lines.append(
                f"| {r['meta']['label']} | {tabs} | {fmt(s['views'], 0)} | {fmt(s['cpu_ms_per_view'], 0)} | {each} | "
                f"{fmt(s['cpu_pct'])} | {fmt(s['idle_cpu_pct'])} | {fmt(s['view_p50_ms'], 0)} / {fmt(s['view_p95_ms'], 0)} / "
                f"{fmt(s['view_max_ms'], 0)} | {fmt(s['view_after_step_p50_ms'], 0)} | {fmt(s['view_repeat_p50_ms'], 0)} | "
                f"{fmt(s['view_wire_kb'], 0)} / {fmt(s['view_raw_kb'], 0)} | {fmt(s['rss_mb_steady'], 0)} | "
                f"{fmt(s['hwm_mb_peak'], 0)} | {s['threads_max']} |")
    lines += ["", "## Startup and throughput", "",
              "| build | tabs runs | listen s | first view s | cold view ms (CPU ms) | RSS at first view MB | login ms | "
              "tight 'none' views/s (CPU-ms/view, p50 ms) | tight 'step' views/s (CPU-ms/view, p50 ms) |",
              "|---|---|---|---|---|---|---|---|---|"]
    for r in results:
        for tabs, s in r["summary"].items():
            tn = (f"{fmt(s.get('tight_none_views_per_s'), 2)} ({fmt(s.get('tight_none_cpu_ms_per_view'), 0)}, "
                  f"{fmt(s.get('tight_none_p50_ms'), 0)})") if s.get("tight_none_views_per_s") else "–"
            tst = (f"{fmt(s.get('tight_step_views_per_s'), 2)} ({fmt(s.get('tight_step_cpu_ms_per_view'), 0)}, "
                   f"{fmt(s.get('tight_step_p50_ms'), 0)})") if s.get("tight_step_views_per_s") else "–"
            lines.append(f"| {r['meta']['label']} | {tabs} | {fmt(s['listen_s'], 2)} | {fmt(s['startup_s'], 2)} | "
                         f"{fmt(s['cold_view_ms'], 0)} ({fmt(s['cold_view_cpu_ms'], 0)}) | {fmt(s['rss_mb_at_first_view'], 0)} | "
                         f"{fmt(s['login_ms'], 0)} | {tn} | {tst} |")
    lines += ["", "## Endpoints (first successful run with the most tabs: count, p50 / p95 / max ms, mean KB wire / raw)", ""]
    for r in results:
        runs = [x for x in r["runs"] if x.get("ok")]
        if not runs:
            continue
        best = max(runs, key=lambda x: x["tabs"])
        lines += [f"**{r['meta']['label']}**, {best['tabs']} tabs, repeat {best['repeat']}:", "",
                  "| endpoint | count | p50 | p95 | max | KB wire | KB raw | gzip-5 KB |", "|---|---|---|---|---|---|---|---|"]
        for ep, s in best["load"]["endpoints"].items():
            gz = best.get("gzip5_bytes_mean", {}).get(ep)
            lines.append(f"| {ep} | {s['count']} | {fmt(s['p50_ms'], 0)} | {fmt(s['p95_ms'], 0)} | {fmt(s['max_ms'], 0)} | "
                         f"{fmt((s['wire_bytes_mean'] or 0) / 1024)} | {fmt((s['raw_bytes_mean'] or 0) / 1024)} | "
                         f"{fmt(gz / 1024 if gz else None)} |")
        sse = best["load"]["sse"]
        lines += ["", f"SSE /data/stream: {sum(x['events'] for x in sse)} events, "
                      f"{sum(x['bytes'] for x in sse) / 1024:.1f} KB over {best['load']['seconds']:.0f} s for {len(sse)} tabs.", ""]
    failed = [(r["meta"]["label"], x) for r in results for x in r["runs"] if not x.get("ok")]
    if failed:
        lines += ["## Failed runs", ""]
        for label, x in failed:
            lines.append(f"- {label} tabs {x['tabs']} repeat {x['repeat']}: {x.get('error', '')[:300]}")
    return "\n".join(lines) + "\n"


# ----------------------------------------------------------------------------------------------- isolation

def bring_up_loopback() -> None:
    import fcntl
    import struct
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    flags = struct.unpack("16sH", fcntl.ioctl(s, 0x8913, struct.pack("16sH", b"lo", 0)))[1]  # SIOCGIFFLAGS
    fcntl.ioctl(s, 0x8914, struct.pack("16sH", b"lo", flags | 1))                             # SIOCSIFFLAGS: IFF_UP
    s.close()


def maybe_isolate(args) -> None:
    """Re-run this script inside a private network namespace (loopback only) so the server cannot reach
    brokers, Telegram or NSE. 'auto' falls back to proxy variables alone when namespaces are not allowed."""
    if args.isolate_net == "inner":
        bring_up_loopback()
        return
    if args.isolate_net == "off" or not shutil.which("unshare"):
        if args.isolate_net == "on":
            raise SystemExit("--isolate-net on: unshare not found")
        return
    for flags in (["-n"], ["-r", "-n"]):
        probe = subprocess.run(["unshare", *flags, "true"], capture_output=True)
        if probe.returncode == 0:
            clean, skip = [], False     # this command line without --isolate-net and its value
            for a in sys.argv[1:]:
                if skip:
                    skip = False
                    continue
                if a == "--isolate-net":
                    skip = True
                    continue
                if a.startswith("--isolate-net="):
                    continue
                clean.append(a)
            os.execvp("unshare", ["unshare", *flags, sys.executable, os.path.abspath(__file__), *clean,
                                  "--isolate-net", "inner"])
    if args.isolate_net == "on":
        raise SystemExit("--isolate-net on: cannot create a network namespace here")
    print("note: no network namespace available; relying on proxy variables only", file=sys.stderr)


# ----------------------------------------------------------------------------------------------- main

def cmd_run(args) -> None:
    maybe_isolate(args)
    args.tabs_list = [int(x) for x in str(args.tabs).split(",") if x.strip()]
    args.tight_tabs = [int(x) for x in str(args.tight_tabs).split(",") if x.strip()]
    if args.cpu is not None and args.cpu >= 0:
        others = set(range(os.cpu_count() or 1)) - {args.cpu}
        if others:
            os.sched_setaffinity(0, others)   # keep the harness off the server's CPU
    else:
        args.cpu = None
    if not args.cmd:
        args.cmd = DEFAULT_CMD
    base = Path(tempfile.mkdtemp(prefix="desk-bench-"))
    meta = {"label": args.label, "cmd": args.cmd, "set_login": args.set_login, "cwd": args.cwd or args.tree,
            "git_rev": git_rev(args.cwd or args.tree), "machine": machine(),
            "started": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
            "network_namespace": args.isolate_net == "inner",
            "params": {"scenario": args.scenario, "tabs": args.tabs_list, "duration": args.duration,
                       "repeats": args.repeats, "idle": args.idle, "poll_seconds": POLL_SECONDS,
                       "cpu": args.cpu, "tight": args.tight, "tight_tabs": args.tight_tabs,
                       "accept_encoding": args.accept_encoding, "stagger": args.stagger, "login": not args.no_login,
                       "companions": args.companion or [], "env": args.env or []}}
    if args.tree:
        meta["python_path"] = str(Path(args.tree).resolve())
    runs = []
    out_path = Path(args.out) if args.out else None
    if args.fresh_probe and not args.prepare:
        print(f"[{args.label}] fresh-database probe: start on an empty database and wait for its one-time work ...",
              flush=True)
        prep = prepare_db(args, base)
        meta["prepare"] = {k: v for k, v in prep.items() if k != "db"}
        meta["prepare"]["note"] = "fresh-database probe only; the runs below use --db"
        print(f"   first view {prep.get('first_view_s', 0):.2f} s, one-time work {prep.get('seconds', 0):.0f} s "
              f"({prep.get('cpu_s', 0):.0f} CPU-s), replay {prep.get('replay_state')}", flush=True)
    if args.prepare:
        print(f"[{args.label}] preparing a warm database (one-time background work on a fresh one) ...", flush=True)
        prep = prepare_db(args, base)
        meta["prepare"] = {k: v for k, v in prep.items() if k != "db"}
        if not prep.get("ok"):
            raise SystemExit("prepare failed: " + str(prep.get("log_tail")))
        print(f"   done in {prep['seconds']:.0f} s ({prep['cpu_s']:.0f} CPU-s), replay {prep.get('replay_state')}, "
              f"db {prep['db_mb']:.0f} MB", flush=True)
        args.db = prep["db"]
    meta["db"] = ("warm copy (prepared by this server)" if args.prepare
                  else f"fresh copy of {args.db} for every run" if args.db else "fresh (empty) for every run")
    if args.db and not args.prepare:
        meta["db_mb"] = round(Path(args.db).stat().st_size / 1e6, 2)

    def save():
        doc = {"meta": meta, "runs": runs, "summary": summarise(runs)}
        if out_path:
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_text(json.dumps(doc, indent=1))
            if args.md:
                Path(args.md).write_text(markdown([doc]))
        return doc

    for rep in range(1, args.repeats + 1):
        for tabs in args.tabs_list:
            print(f"[{args.label}] tabs={tabs} repeat={rep} scenario={args.scenario} ...", flush=True)
            r = one_run(args, tabs, rep, base)
            runs.append(r)
            if r.get("ok"):
                L = r["load"]
                print(f"   startup {r['startup']['first_view_s']:.1f}s (cold view {r['startup']['cold_view_ms']:.0f} ms), "
                      f"views {L['views']}, CPU {L['cpu_pct']:.1f}%, {L['cpu_ms_per_view'] or 0:.0f} CPU-ms/view, "
                      f"view p50 {L['view_latency']['p50_ms'] or 0:.0f} ms, RSS {L['rss_mb_steady'] or 0:.0f} MB, "
                      f"HWM {r['peak']['hwm_mb']:.0f} MB", flush=True)
                for t in r.get("tight", []):
                    print(f"   tight {t['action']}: {t['views_per_s']:.2f} views/s, {t['cpu_ms_per_view']:.0f} CPU-ms/view",
                          flush=True)
            else:
                print(f"   FAILED: {r.get('error')}", flush=True)
            save()
    doc = save()
    shutil.rmtree(base, ignore_errors=True)
    print(markdown([doc]))


def cmd_report(args) -> None:
    docs = [json.loads(Path(p).read_text()) for p in args.files]
    text = markdown(docs)
    if args.out:
        Path(args.out).write_text(text)
    print(text)


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="command", required=True)
    r = sub.add_parser("run", help="start the server and benchmark it")
    r.add_argument("--label", default="desk")
    r.add_argument("--cmd", help="server command; placeholders {port} {host} {db} {login} {home} {python} "
                                 f"(default: {DEFAULT_CMD})")
    r.add_argument("--tree", help="Python desk source tree: used as cwd and PYTHONPATH")
    r.add_argument("--cwd", help="working directory for the server")
    r.add_argument("--env", action="append", help="extra KEY=VALUE for the server (repeatable)")
    r.add_argument("--companion", action="append",
                   help="another process to start and sample beside the server, same placeholders, e.g. "
                        "\"{python} -m optionselling.cli exit-guard --db {db}\"")
    r.add_argument("--db", help="start from a copy of this database instead of a fresh one")
    r.add_argument("--prepare", action="store_true",
                   help="first run the server once on a fresh database until its one-time background work is done "
                        "(track-record replay), then start every run from a copy of that database")
    r.add_argument("--fresh-probe", action="store_true",
                   help="like --prepare (start on an empty database, wait for the one-time work, record it), but the "
                        "runs still use --db, so several servers can be measured on the same data")
    r.add_argument("--save-prepared", help="keep the prepared database here (to give other servers the same data)")
    r.add_argument("--prepare-timeout", type=float, default=3600.0)
    r.add_argument("--prepare-idle-pct", type=float, default=5.0)
    r.add_argument("--login-file", help="use this login file (password must be the harness's) instead of a new one")
    r.add_argument("--login-iterations", type=int, default=600_000)
    r.add_argument("--set-login", help="make the login with the server's own command, e.g. \"{python} -m "
                                       "optionselling.cli set-login --username {user} --login-file {login} "
                                       "--password-stdin\" (placeholders as --cmd; password on stdin)")
    r.add_argument("--no-login", action="store_true", help="the command runs without a login (e.g. --no-login)")
    r.add_argument("--scenario", choices=("autorun", "step", "refresh", "idle"), default="autorun")
    r.add_argument("--tabs", default="1,3,5")
    r.add_argument("--duration", type=float, default=120.0, help="seconds of polling per run")
    r.add_argument("--repeats", type=int, default=2)
    r.add_argument("--idle", type=float, default=10.0, help="seconds of idle baseline after the first view")
    r.add_argument("--settle-max", type=float, default=120.0,
                   help="after the first view, wait up to this long for startup work to finish (0: no wait)")
    r.add_argument("--settle-pct", type=float, default=3.0, help="settled when CPU over 5 s is under this %%")
    r.add_argument("--tight", type=float, default=30.0, help="seconds per tight-loop mode (0: skip)")
    r.add_argument("--tight-tabs", default="1", help="run the tight loops after runs with these tab counts")
    r.add_argument("--cpu", type=int, default=0, help="CPU to pin the server to (-1: no pinning)")
    r.add_argument("--accept-encoding", default="gzip, deflate")
    r.add_argument("--no-stagger", dest="stagger", action="store_false", help="start all tabs at the same moment")
    r.add_argument("--startup-timeout", type=float, default=600.0)
    r.add_argument("--sample-every", type=float, default=1.0)
    r.add_argument("--samples", action="store_true", help="keep the per-second /proc samples in the JSON")
    r.add_argument("--keep", action="store_true", help="keep each run's temp folder (db, log)")
    r.add_argument("--isolate-net", default="auto", choices=("auto", "on", "off", "inner"))
    r.add_argument("--out", help="JSON results file")
    r.add_argument("--md", help="also write a markdown table here")
    r.set_defaults(fn=cmd_run)
    rp = sub.add_parser("report", help="markdown from result files")
    rp.add_argument("files", nargs="+")
    rp.add_argument("--out")
    rp.set_defaults(fn=cmd_report)
    args = ap.parse_args()
    args.fn(args)


if __name__ == "__main__":
    main()
