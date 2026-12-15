"""Golden data for the server crate: the HTTP layer of optionselling/webui.py (handle_request and
make_handler) run against a stub DeskState whose methods echo their arguments (with triggers for errors,
NaN payloads and large bodies), on real sockets, recording each answer's status, headers (without Date and
Server) and body; plus the Python standard-library pieces the layer relies on (int(), fromisoformat,
urlparse/parse_qs, json.loads errors, json.dumps of floats).

Run from the repo root: python3 -I python/golden/gen_server.py [out.json]
"""
import gzip
import logging
import hashlib
import json
import random
import socket
import sys
import threading
from datetime import date, datetime
from http.server import ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "python"))

from optionselling import webui  # noqa: E402
from optionselling.clock import localize  # noqa: E402
from optionselling.config import DEFAULT  # noqa: E402
from optionselling.desk_login import DeskLogin, LockoutRules, LoginSL, hash_password  # noqa: E402
from optionselling.feeds import BrokerConfigError, TokenExpiredError  # noqa: E402

logging.disable(logging.CRITICAL)
PASSWORD = "golden-pass-123"   # made up for this generator
SALT = bytes(range(16))


def big_payload():
    return {"m": "big", "rows": [{"i": i, "x": i * 0.1 + 1e-7, "s": "é" * (i % 3), "neg": -i / 7}
                                  for i in range(1500)]}


class StubState:
    """Stands in for DeskState: every method echoes what the router passed it."""

    def __init__(self):
        self.cfg = DEFAULT
        self.seed = 7
        self.steps = 0
        self.dirty = False
        self._closed = False
        self._tick_cond = threading.Condition()

    @staticmethod
    def _echo(name, *args):
        return {"m": name, "args": list(args)}

    @staticmethod
    def _trigger(value):
        """Special behaviour keyed by a text argument (search q, view body 'do')."""
        if value == "nan":
            return {"x": [1.0, float("nan")]}
        if value == "inf":
            return {"x": float("-inf")}
        if value == "boom":
            raise KeyError("boom")
        if value == "bad":
            raise ValueError("bad input here")
        if value == "token":
            raise TokenExpiredError("token expired; paste today's token")
        if value == "cfg":
            raise BrokerConfigError("no broker set up")
        if value == "big":
            return big_payload()
        return None

    def broker_status(self): return self._echo("broker_status")
    def groww_status(self): return self._echo("groww_status")
    def groww_action(self, req): return self._echo("groww_action", req)
    def simlab_state(self, mode): return self._echo("simlab_state", mode)
    def autorun_status(self, since): return self._echo("autorun_status", since)

    def search(self, q, limit=25):
        special = self._trigger(q)
        return special if special is not None else self._echo("search", q, limit)

    def simlab_index_strip(self): return self._echo("simlab_index_strip")
    def lookup_quote(self, code): return self._echo("lookup_quote", code)

    def reset(self, seed):
        self.seed = seed
        self.steps = 0

    def advance(self):
        self.steps += 1

    def synthetic_view(self): return {"m": "synthetic_view", "seed": self.seed, "steps": self.steps}
    def models_page(self): return self._echo("models_page")
    def track_record_page(self): return self._echo("track_record_page")

    def stored_view(self, at):
        return self._echo("stored_view", at.isoformat() if at is not None else None)

    def notify_status(self): return self._echo("notify_status")
    def captures(self, day): return self._echo("captures", day.isoformat() if day else None)
    def opening_runs(self): return self._echo("opening_runs")
    def chart_data(self, days, rule): return self._echo("chart_data", days, rule)
    def algo_view(self): return self._echo("algo_view")
    def algo_report(self, sim_id): return self._echo("algo_report", sim_id)
    def footprint_view(self, query): return self._echo("footprint_view", query)

    def health(self):
        out = {"m": "health", "dirty": self.dirty}
        self.dirty = False
        return out

    def trade_history(self, limit): return self._echo("trade_history", limit)

    def coverage(self, start, end):
        return self._echo("coverage", start.isoformat() if start else None, end.isoformat() if end else None)

    def view(self, req):
        if isinstance(req, dict):
            special = self._trigger(req.get("do"))
            if special is not None:
                return special
        return self._echo("view", req)

    def configure_broker(self, req): return self._echo("configure_broker", req)
    def simlab_action(self, req): return self._echo("simlab_action", req)
    def autorun_action(self, req): return self._echo("autorun_action", req)
    def watch_action(self, req): return self._echo("watch_action", req)
    def notify_action(self, req): return self._echo("notify_action", req)
    def opening_action(self, req): return self._echo("opening_action", req)
    def algo_action(self, req): return self._echo("algo_action", req)
    def history_action(self, req, offline=False): return self._echo("history_action", req, offline)
    def fill_demo(self, days): return self._echo("fill_demo", days)

    def stream_snapshot(self):
        return {"seq": 1, "ticks": {"NIFTY": {"ltp": 24000.5}}, "note": "é"}


webui.export_bundle = lambda state, source: {"m": "export_bundle", "args": [source]}
webui.import_bundle = lambda state, bundle, prefix: {"m": "import_bundle", "args": [bundle, prefix]}


class FixedClock:
    def __call__(self):
        return 1000.0


def start(login: bool):
    state = StubState()
    sl = None
    if login:
        sl = LoginSL(DeskLogin("desk_user", hash_password(PASSWORD, 1000, SALT)),
                     LockoutRules(max_failures=2, lockout_seconds=30), clock=FixedClock())
    server = ThreadingHTTPServer(("127.0.0.1", 0), webui.make_handler(state, sl))
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def exchange(port, raw: bytes, sse=False) -> bytes:
    with socket.create_connection(("127.0.0.1", port), timeout=20) as s:
        s.sendall(raw)
        data = b""
        while True:
            chunk = s.recv(65536)
            if not chunk:
                break
            data += chunk
            if sse and b"\r\n\r\n" in data and data.split(b"\r\n\r\n", 1)[1].count(b"\n\n") >= 1:
                break
    return data


def summarize_body(body: bytes) -> dict:
    if len(body) > 4096:
        return {"len": len(body), "sha256": hashlib.sha256(body).hexdigest()}
    return {"text": body.decode("latin-1")}


def parse_response(data: bytes) -> dict:
    if not data.startswith(b"HTTP/"):
        return {"bare": True, "body": summarize_body(data)}
    head, _, body = data.partition(b"\r\n\r\n")
    lines = head.decode("latin-1").split("\r\n")
    _, code, reason = lines[0].split(" ", 2)
    headers = []
    gz = False
    for line in lines[1:]:
        name, _, value = line.partition(": ")
        if name in ("Date", "Server"):
            continue
        if name == "Set-Cookie" and value.startswith("desk_session=") and not value.startswith("desk_session=;"):
            value = "desk_session=<token>;" + value.split(";", 1)[1]
        if name == "Content-Encoding" and value == "gzip":
            gz = True
        headers.append([name, value])
    if gz:
        body = gzip.decompress(body)
        headers = [[n, "<gz>" if n == "Content-Length" else v] for n, v in headers]
    return {"code": int(code), "reason": reason, "headers": headers, "gzip": gz, "body": summarize_body(body)}


def req(method, path, body=None, headers=None, version="HTTP/1.1"):
    lines = [f"{method} {path} {version}", "Host: 127.0.0.1", "Connection: close"]
    for name, value in (headers or {}).items():
        lines.append(f"{name}: {value}")
    data = b""
    if body is not None:
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        if not any(n.lower() == "content-length" for n in (headers or {})):
            lines.append(f"Content-Length: {len(data)}")
    return ("\r\n".join(lines) + "\r\n\r\n").encode("latin-1") + data


GZ = {"Accept-Encoding": "gzip, deflate"}

OPEN_REQUESTS = [
    req("GET", "/"), req("GET", "/index.html"), req("GET", "/app.js"), req("GET", "/style.css"),
    req("GET", "/login"), req("GET", "/login.html"), req("GET", "/login.js"), req("GET", "/shell.js"),
    req("GET", "/footprint.js"), req("GET", "/charts.js"), req("GET", "/lightweight-charts.js"), req("GET", "/algo.js"),
    req("GET", "/algo-report"), req("GET", "/data/algo/report?sim=p5m"), req("GET", "/data/algo/report"),
    req("GET", "/data/algo/report?sim=" + "q" * 30 + "&sim=p1"), req("GET", "/data/algo/report?sim="),
    req("GET", "/nope"), req("GET", "/auth/status"), req("GET", "/auth/login"),
    req("GET", "/data/broker"), req("GET", "/data/groww"), req("GET", "/data/groww?sync=1"),
    req("GET", "/data/groww?sync=1&segment=CASH"), req("GET", "/data/simlab"), req("GET", "/data/health"),
    req("GET", "/data/simlab?source_mode=live"), req("GET", "/data/autorun"), req("GET", "/data/autorun?since=5"),
    req("GET", "/data/autorun?since=abc"), req("GET", "/data/autorun?since="), req("GET", "/data/search?q=nifty"),
    req("GET", "/data/search?q=nifty&limit=100"), req("GET", "/data/search?limit=0"), req("GET", "/data/search?limit=x"),
    req("GET", "/data/search?limit=+7_0"),
    req("GET", "/data/search?q=nan"), req("GET", "/data/search?q=inf"), req("GET", "/data/search?q=boom"),
    req("GET", "/data/search?q=bad"), req("GET", "/data/search?q=token"), req("GET", "/data/search?q=cfg"),
    req("GET", "/data/search?q=big"), req("GET", "/data/search?q=big", headers=GZ),
    req("GET", "/data/search?q=a%20b+c&q=second"), req("GET", "/data/search?q=%E2%82%AC%ff%4"),
    req("GET", "/data/search;p=1?q=params"), req("GET", "//data/search?q=slashes"), req("GET", "/data/search?q=frag#x=1"),
    req("GET", "/data/search?q=caf\xe9"),
    req("GET", "/data/indices"), req("GET", "/data/indices?for=market"), req("GET", "/data/quote"),
    req("GET", "/data/quote?code=NIFTY"), req("GET", "/data/synthetic"), req("GET", "/data/synthetic?advance=1"),
    req("GET", "/data/synthetic?advance=1"), req("GET", "/data/synthetic?seed=9"), req("GET", "/data/synthetic?seed=9&advance=1"),
    req("GET", "/data/synthetic?reset=1"), req("GET", "/data/synthetic?seed=x"), req("GET", "/data/synthetic?seed=7&reset=1"),
    req("GET", "/data/health"),
    req("GET", "/data/models"), req("GET", "/data/track_record"), req("GET", "/data/stored"),
    req("GET", "/data/stored?at=2026-12-01T11:07"), req("GET", "/data/stored?at=2026-12-01T11:07:00%2B05:30"),
    req("GET", "/data/stored?at=2026-12-01T05:37:00Z"), req("GET", "/data/stored?at=2026-12-01 11:07:00-04:00"),
    req("GET", "/data/stored?at=not-a-time"), req("GET", "/data/stored?at=2026-12-01T25:00"),
    req("GET", "/data/stored?at=20261201T1107"), req("GET", "/data/stored?at=2026-W49-2T10:00"),
    req("GET", "/data/notify"), req("GET", "/data/captures"), req("GET", "/data/captures?day=2026-12-01"),
    req("GET", "/data/captures?day=2026-13-01"), req("GET", "/data/captures?day=xyz"), req("GET", "/data/captures?day=20261201"),
    req("GET", "/data/opening"), req("GET", "/data/chart"), req("GET", "/data/chart?days=10&rule=abc"),
    req("GET", "/data/chart?rule=" + "r" * 70), req("GET", "/data/chart?days=x"), req("GET", "/data/algo"),
    req("GET", "/data/footprint?code=DEMO&tf=5&tf=10&row=x&empty="), req("GET", "/data/export"),
    req("GET", "/data/export?source=simlab"), req("GET", "/data/trades"), req("GET", "/data/trades?limit=5"),
    req("GET", "/data/coverage?start=2026-12-01&end=2026-12-05"), req("GET", "/data/coverage?start=bad"),
    req("GET", "/data/coverage?end=2026-02-30"), req("GET", "/data/stream", headers={}),
    req("POST", "/data/view", {}), req("POST", "/data/view", {"a": [1, 2.5, "é", None, True], "b": {"c": -0.0}}),
    req("POST", "/data/view", b"{"), req("POST", "/data/view", b"[1,]"), req("POST", "/data/view", b""),
    req("POST", "/data/view", b"\xff"), req("POST", "/data/view", b"  [1, 2]  "), req("POST", "/data/view", b"\"\\ud83d\\ude00\""),
    req("POST", "/data/view", b"{\"a\": 1} x"), req("POST", "/data/view", b"[" * 10000 + b"]" * 10000),
    req("POST", "/data/view", b"\xef\xbb\xbf{\"bom\": 1}"), req("POST", "/data/view", "{\"u\": \"\u20ac\"}".encode("utf-16")),
    req("POST", "/data/view", {"do": "big"}), req("POST", "/data/view", {"do": "big"}, headers=GZ),
    req("POST", "/data/view", {"do": "nan"}), req("POST", "/data/view", {"do": "inf"}),
    req("POST", "/data/view", {"do": "boom"}), req("POST", "/data/view", {"do": "bad"}), req("POST", "/data/view", {"do": "token"}),
    req("POST", "/data/view", {"do": "cfg"}), req("GET", "/data/health"),
    req("POST", "/data/broker", {"broker": "indstocks"}), req("POST", "/data/groww", {"action": "x"}),
    req("POST", "/data/simlab", {"a": 1}), req("POST", "/data/autorun", {"on": True}), req("POST", "/data/watch", {}),
    req("POST", "/data/notify", {"action": "test"}), req("POST", "/data/opening", {}), req("POST", "/data/algo", {}),
    req("POST", "/data/import", {"bundle": {"x": 1}, "prefix": "Q-"}), req("POST", "/data/import", {"a": 1}),
    req("POST", "/data/import", {"bundle": {}, "prefix": ""}), req("POST", "/data/import", [1, 2]),
    req("POST", "/data/import", "text"), req("POST", "/data/history", {"day": "2026-12-01"}),
    req("POST", "/data/fill-demo"), req("POST", "/data/fill-demo?days=50"), req("POST", "/data/fill-demo?days=0"),
    req("POST", "/data/fill-demo?days=x"), req("POST", "/data/unknown", {}), req("POST", "/", {}), req("POST", "/app.js"),
    req("POST", "/data/view", b"", headers={"Content-Length": "2000000"}),
    req("POST", "/data/view", b"", headers={"Content-Length": "abc"}),
    req("POST", "/data/view", b"{}", headers={"Content-Length": " 2 "}),
    req("POST", "/auth/login", {"username": "x"}), req("POST", "/auth/logout", {}), req("GET", "/data/health"),
    req("HEAD", "/"), req("OPTIONS", "/data/view"), req("PUT", "/data/view", {}),
    b"GET / HTTP/2.0\r\n\r\n", b"GET / HTTP/1.x\r\n\r\n", b"GET / HTTP/1.1 extra\r\n\r\n", b"GET /a b HTTP/1.1\r\n\r\n",
    b"GET /data/broker\r\n\r\n", b"POST /\r\n\r\n", b"GET\r\n\r\n",
    ("GET / HTTP/1.1\r\n" + "".join(f"X-{i}: 1\r\n" for i in range(101)) + "\r\n").encode(),
]

LOGIN_REQUESTS = [
    req("GET", "/"), req("GET", "/index.html"), req("GET", "/login"), req("GET", "/login.js"), req("GET", "/style.css"),
    req("GET", "/app.js"), req("GET", "/data/synthetic"), req("GET", "/data/captures"), req("POST", "/data/view", {}),
    req("GET", "/data/stream"), req("GET", "/auth/status"), req("GET", "/nope"),
    req("POST", "/auth/login", {"username": "desk_user", "password": "wrong"}),
    req("POST", "/auth/login", {"username": "desk_user", "password": PASSWORD}),
    req("GET", "/", headers={"Cookie": "{COOKIE}"}), req("GET", "/login", headers={"Cookie": "a=1; {COOKIE}; b=2"}),
    req("GET", "/data/synthetic", headers={"Cookie": "{COOKIE}"}), req("GET", "/auth/status", headers={"Cookie": "{COOKIE}"}),
    req("GET", "/data/synthetic", headers={"Cookie": "desk_session=forged.token"}),
    req("POST", "/auth/logout", {}, headers={"Cookie": "{COOKIE}"}),
    req("GET", "/data/synthetic", headers={"Cookie": "{COOKIE}"}),
    req("POST", "/auth/login", b"[1]"), req("POST", "/auth/login", b"{"), req("POST", "/auth/login", b"",
                                                                              headers={"Content-Length": "2000000"}),
    req("POST", "/auth/login", {"username": 5, "password": None}),
    req("POST", "/auth/login", {"username": "desk_user", "password": "wrong"}),
    req("POST", "/auth/login", {"username": "desk_user", "password": PASSWORD}),
    req("GET", "/auth/status"), req("POST", "/auth/logout", b"{"),
]


def run_scenario(name, login, requests):
    server = start(login)
    port = server.server_address[1]
    cookie = ""
    out = []
    for raw in requests:
        raw = raw.replace(b"{COOKIE}", cookie.encode())
        sse = b" /data/stream" in raw.split(b"\r\n", 1)[0]
        data = exchange(port, raw, sse=sse)
        res = parse_response(data)
        for h in res.get("headers", []):
            if h[0] == "Set-Cookie" and "Max-Age=0" not in h[1]:
                token = data.split(b"Set-Cookie: ", 1)[1].split(b";", 1)[0].decode()
                cookie = token
        out.append({"request": raw.decode("latin-1"), "response": res})
    server.shutdown()
    server.server_close()
    return {"name": name, "login": login, "exchanges": out}


# ---- handle_request called directly (as the in-browser build does, offline=True, and as session_works does) ----

DIRECT_CALLS = [
    ("GET", "/data/broker", b""), ("GET", "/data/groww?sync=1", b""), ("GET", "/data/search?q=x", b""),
    ("GET", "/data/quote?code=A", b""), ("GET", "/data/stream", b""), ("POST", "/data/watch", b"{}"),
    ("POST", "/data/broker", b"{}"), ("POST", "/data/groww", b"{}"), ("GET", "/data/captures", b""),
    ("GET", "/data/captures?day=2026-12-01", b""), ("POST", "/data/history", b"{\"day\": \"2026-12-01\"}"),
    ("GET", "/data/trades", b""), ("GET", "/data/simlab", b""), ("GET", "/data/indices", b""),
    ("GET", "/data/search?q=nan", b""), ("POST", "/data/view", b"{\"do\": \"inf\"}"), ("PUT", "/data/view", b"{}"),
    ("GET", "data/broker", b""), ("GET", "http://host/data/broker?x=1", b""), ("GET", "/data/broker#frag", b""),
    ("POST", "/data/view", b"x" * 1_000_001), ("POST", "/data/import", b"{" + b" " * 1_000_001 + b"}"),
    ("POST", "/data/import", b"[1]"), ("POST", "/data/view", b"[1]"), ("GET", "/data/stored?at=2026-12-01T11:07", b""),
    ("GET", "/data/autorun?since=-4", b""), ("GET", "/data/search?limit=-9", b""), ("POST", "/data/fill-demo?days=7", b""),
]


def direct_calls():
    out = []
    for offline in (False, True):
        state = StubState()
        for method, path, body in DIRECT_CALLS:
            status, payload = webui.handle_request(state, method, path, body, offline=offline)
            try:
                text = json.dumps(payload, allow_nan=False)
            except ValueError as err:
                text = f"ValueError: {err}"
            out.append({"offline": offline, "method": method, "path": path, "body_len": len(body),
                        "body": body.decode("latin-1") if len(body) < 200 else None,
                        "status": int(status), "payload": text})
    return out


# ---- standard library pieces ----------------------------------------------------------------------------

def outcome(fn, arg):
    try:
        return {"ok": fn(arg)}
    except Exception as err:  # noqa: BLE001
        return {"error": f"{type(err).__name__}: {err}"}


def dt_text(d):
    return [d.isoformat(), localize(d, DEFAULT).isoformat()]


INT_CASES = ["5", " 12 ", "+7", "-3", "1_000", "1__0", "_1", "1_", "1.5", "", " ", "abc", "it's", "٣", "0x10", "00012",
             "99999999999999999999999", "-", "+"]
DATE_CASES = ["2026-12-01", "20261201", "2026-W49-2", "2026W492", "2026-W49", "2026W49", "2026-13-01", "2026-02-30",
              "2028-02-29", "0000-01-01", "xyz", "2026-12-1", "2026-12-01T10:00", "20261201xx", "2026-W53-1", "2020-W53-7",
              "2026-W00-1", "2026-W10-8", "2026-12", "202612-01", "2026-1201", "２０２６-12-01"]
DATETIME_CASES = ["2026-12-01T11:07", "2026-12-01 11:07:00+05:30", "2026-12-01T11:07Z", "2026-12-01", "20261201T1107",
                  "not-a-time", "2026-12-01T25:00", "2026-12-01T11", "2026-12-01T11:07:05.123", "2026-12-01T11:07:05,5",
                  "2026-12-01T24:00", "2026-12-01T11:07+24:00", "2026-12-01T11:07:00.1234567", "2026-12-01T11:07:00.",
                  "2026-12-01T1107", "2026-12-01T11:0", "2026-W01T10:00", "20261201xx", "2026-12-01x",
                  "2026-12-01T11:07-05", "2026-12-01T11:07+0530", "2026W017", "2026-12-01T11:07:00+05:30:15",
                  "2026-12-01T11:07z", "2026-12-01 ", "2026-12-01T11:07:60", "2026-12-01T11:60", "2026-12-01T110705123",
                  "2026-12-01T11:07:05.5+05:30", "2026-12-01T11:07:05Z", "2026-12-01T11:07:05+00:00", "2026-12-01T11:07-00:00",
                  "2026-12-01T11:07:05.000001", "2026", "2026-W5", "2026-W53T10", "2026-12-01T11:07+05", "2026-12-01T11:07+5"]
URL_CASES = ["/data/x;a=b?q=1&r=%41+b#frag", "/a/b;c/d;e?x", "http://host:80/p?q", "//netloc/p", "/p?q?r#s#t", "/p#f?q",
             "mailto:x@y", "/data/search?q=caf\xe9%C3%A9", "\x01/lead", "/a\tb", "https://[::1]/x", "/;only"]
QS_CASES = ["a=1&b=2&a=3", "a=&b", "a=%41%4", "+=+", "a=%E2%82%AC%ff", "a=caf\xe9%C3%A9", "&&a=1&", "a==b", "%zz=1",
            "x=1;y=2"]
JSON_CASES = ["", "[1,]", "{\"a\":1,}", "{\"a\" 1}", "{1:2}", "[1 2]", "\"abc", "\"a\\x\"", "\"\\u12x4\"", "nul", "01", "-",
              "1.", "{\"a\":1}x", "\"a\nb\"", "[", "{", "{\"a\":", "\"\\", " \n [1,\n x]", "[\"é\",x]", "1e5", "-0", "-0.0",
              "1E+2", "1e", "1.5e-3", "[1, 2.0, \"x\", null, true, false, {}]", "{\"a\": {\"b\": [\"\\u00e9\\ud83d\\ude00\"]}}",
              "123456789012345678", "\"\\/\\b\\f\\n\\r\\t\"", "[1,\n2,\n{\"k\": 3,}]", "{\"a\":1 \"b\":2}", "[,]", "\t", "{} ",
              "\"\\u"]


def float_cases():
    rng = random.Random(42)
    xs = [0.1, 1e-4, 9.999e-5, 1e16, 9.999999999999998e15, 1e22, 5e-324, 1.7976931348623157e308, 123456.789, -2.5,
          100.0, 1e15, 0.30000000000000004, 2 / 3, 1e-7, 123e-20]
    for _ in range(400):
        xs.append(rng.uniform(-1, 1) * 10 ** rng.randint(-12, 20))
    for _ in range(100):
        xs.append(round(rng.uniform(0, 30000), rng.randint(0, 4)))
    for _ in range(60):   # exact ties between two shortest reprs (dtoa takes the even digit)
        xs.append(rng.choice([1, -1]) * (rng.randint(2 ** 49, 2 ** 50) + rng.choice([0.25, 0.75])))
        xs.append(rng.randint(2 ** 52, 2 ** 53) * 2.0 ** rng.randint(1, 8) + 0.0)
    return xs


def main(path):
    out = {"scenarios": [run_scenario("open", False, OPEN_REQUESTS), run_scenario("login", True, LOGIN_REQUESTS)]}
    out["direct"] = direct_calls()
    out["int"] = [[c, outcome(int, c)] for c in INT_CASES]
    out["date"] = [[c, outcome(lambda s: date.fromisoformat(s).isoformat(), c)] for c in DATE_CASES]
    out["datetime"] = [[c, outcome(lambda s: dt_text(datetime.fromisoformat(s)), c)] for c in DATETIME_CASES]
    out["url"] = [[c, outcome(lambda s: list(urlparse(s)), c)] for c in URL_CASES]
    out["qs"] = [[c, parse_qs(c)] for c in QS_CASES]
    out["json"] = [[c, outcome(lambda s: json.dumps(json.loads(s)), c)] for c in JSON_CASES]
    xs = float_cases()
    out["floats"] = {"values": xs, "dumps": json.dumps(xs)}
    Path(path).write_text(json.dumps(out, indent=1))
    print(f"wrote {path} ({Path(path).stat().st_size // 1024} KB)")


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else str(ROOT / "rust/golden/data/server.json"))
