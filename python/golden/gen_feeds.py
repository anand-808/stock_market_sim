"""Golden data for the feeds crate.

* SyntheticFeed chains for several seeds, settings and times across sessions (full ChainFrame records), with the
  ticks and global cues drawn in between (same random draws in the same order).
* The Indstocks feed and the Groww trader run against recording fakes: every request (method, URL, params,
  headers with the token redacted, JSON body, timeout) and the canned response it got, then what each call
  returned. The Rust test replays the responses and checks the same requests and the same results.
* The pure helpers (expiry parsing, instrument rows, WebSocket frames, JWT expiry, token resets).
* session_store.backfill and desk_merge: the trade history a Python export carries, imported into a store
  next to existing trades, and the positions merge.

Run from the repo root: python3 -I python/golden/gen_feeds.py [out.json]
"""
import base64
import json
import math
import os
import pickle
import sqlite3
import sys
import tempfile
import threading
import types
from datetime import date, datetime, time, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "python"))

os.environ.pop("INDSTOCKS_TOKEN", None)

import dataclasses  # noqa: E402

from optionselling import desk_merge, feeds, groww, session_store  # noqa: E402
from optionselling.clock import market_zone  # noqa: E402
from optionselling.config import DEFAULT as cfg  # noqa: E402
from optionselling.feeds import SyntheticFeed, IndstocksFeed  # noqa: E402
from optionselling.telemetry import TelemetryStore  # noqa: E402

DATA = ROOT / "rust" / "golden" / "data"
ZONE = market_zone(cfg)


def clean(o):
    if isinstance(o, float):
        return o if math.isfinite(o) else None
    if isinstance(o, dict):
        return {str(k): clean(v) for k, v in o.items()}
    if isinstance(o, (list, tuple)):
        return [clean(v) for v in o]
    if isinstance(o, set):
        return sorted(clean(v) for v in o)
    if isinstance(o, datetime):
        return o.isoformat()
    if isinstance(o, date):
        return o.isoformat()
    if isinstance(o, time):
        return o.isoformat()
    if isinstance(o, frozenset):
        return sorted(clean(v) for v in o)
    if isinstance(o, types.SimpleNamespace):
        return clean(vars(o))
    if hasattr(o, "value") and type(o).__module__.startswith("optionselling"):
        return o.value
    return o


def at(day, hh, mm, ss=0, us=0):
    return datetime.combine(day, time(hh, mm, ss, us), ZONE)


def err_json(err):
    return {"error": type(err).__name__, "message": str(err)}


def attempt(fn):
    try:
        return {"ok": clean(fn())}
    except Exception as err:  # noqa: BLE001
        return err_json(err)


# ---- SyntheticFeed ----------------------------------------------------------------------------------------------

def synthetic_cases():
    d1 = date(2026, 11, 30)   # Monday
    cases = []

    def run(name, kwargs, script):
        feed = SyntheticFeed(cfg=cfg, **kwargs)
        out = []
        for step in script:
            op = step[0]
            if op == "frame":
                out.append({"op": "frame", "at": step[1].isoformat(), "frame": clean(feed.fetch_frame(step[1]).to_record())})
            elif op == "tick":
                out.append({"op": "tick", "tick": clean(list(feed.fetch_tick(step[1])))})
            elif op == "cues":
                out.append({"op": "cues", "cues": clean(feed.fetch_global_cues(step[1]))})
            elif op == "drift":
                feed.pending_drift = step[1]
                out.append({"op": "drift", "value": step[1]})
            elif op == "vix":
                feed.vix = step[1]
                out.append({"op": "vix", "value": step[1]})
            elif op == "expiries":
                out.append({"op": "expiries", "at": step[1].isoformat(),
                            "expiries": [e.isoformat() for e in feed.expiries_for(step[1])]})
        args = {k: (v.isoformat() if isinstance(v, date) else [e.isoformat() for e in v] if k == "expiries" else
                    list(v) if isinstance(v, tuple) else v) for k, v in kwargs.items()}
        cases.append({"name": name, "args": args, "steps": out})

    run("default", {}, [
        ("frame", at(d1, 9, 15)), ("tick", None), ("frame", at(d1, 9, 20)), ("cues", None),
        ("frame", at(d1, 10, 30, 0, 500000)), ("frame", at(d1, 15, 30)),
        ("drift", 0.012), ("frame", at(d1 + timedelta(days=1), 9, 15)), ("tick", None), ("cues", None),
        ("vix", 17.5), ("frame", at(d1 + timedelta(days=1), 9, 16, 7, 123456)),
        ("frame", at(d1 + timedelta(days=4), 15, 29)),     # Friday: the leads roll over the weekend
    ])
    run("conftest", {"seed": 11, "move_spot": False}, [
        ("frame", at(date(2026, 12, 1), 10, 30)), ("frame", at(date(2026, 12, 1), 10, 35)), ("tick", None),
    ])
    run("shaped", {"spot": 25123.4, "vix": 18.0, "seed": 3, "slope": -0.4, "curvature": 2.0, "strike_step": 100.0,
                   "strikes_each_side": 10, "expiries": [date(2026, 12, 9), date(2026, 12, 2)], "rate": 0.07,
                   "realized_ratio": 0.8, "wall_steps": 3, "trough_steps": -4, "price_tick": 0.1}, [
        ("frame", at(d1, 9, 15)), ("frame", at(d1, 11, 0)), ("cues", None), ("frame", at(d1, 14, 45, 30)),
        ("frame", at(date(2026, 12, 2), 15, 30)),         # on the first expiry's last minute
    ])
    run("anchored", {"seed": 5, "expiry_base": date(2026, 11, 26), "expiry_lead_days": (0, 7)}, [
        ("expiries", at(d1, 9, 15)), ("frame", at(d1, 9, 15)), ("frame", at(date(2026, 12, 3), 9, 15)),
        ("expiries", at(date(2026, 12, 4), 9, 15)), ("frame", at(date(2026, 12, 10), 15, 0)),
    ])
    run("three_leads", {"seed": 21, "expiry_lead_days": (1, 8, 15), "strikes_each_side": 6, "move_spot": True}, [
        ("expiries", at(date(2026, 12, 4), 10, 0)), ("frame", at(date(2026, 12, 4), 10, 0)),
        ("frame", at(date(2026, 12, 4), 10, 0)),            # the same moment twice: no move
        ("frame", at(date(2026, 12, 7), 9, 15)), ("cues", None),
    ])
    return cases


# ---- recording fakes --------------------------------------------------------------------------------------------

class FakeResp:
    def __init__(self, status_code=200, text="", json_data=None, headers=None):
        self.status_code = status_code
        self._text = text
        self._json = json_data
        self.headers = headers or {}

    @property
    def text(self):
        return self._text if self._text else json.dumps(self._json if self._json is not None else {})

    def json(self):
        return self._json if self._json is not None else json.loads(self._text)


class Clock:
    def __init__(self, now, wall):
        self.now = now
        self.wall = wall
        self.sleeps = []

    def time(self):
        return self.wall

    def sleep(self, s):
        self.sleeps.append(s)

    def monotonic(self):
        import time as _t
        return _t.monotonic()


def install_clock(clock):
    feeds.now_local = lambda cfg=None: clock.now
    feeds._wallclock = clock


class Recorder:
    """http_get(url, headers=, params=, timeout=) answering from `route` and keeping every request."""

    def __init__(self, route, token_of):
        self.route = route
        self.token_of = token_of
        self.calls = []

    def __call__(self, url, headers=None, params=None, timeout=20):
        resp = self.route(url, params or {})
        tok = self.token_of()
        hdrs = {k: ("<token>" if (k == "Authorization" and v == tok) else v) for k, v in (headers or {}).items()}
        self.calls.append({
            "request": {"url": url, "params": dict(params) if params is not None else None, "headers": hdrs,
                        "timeout": timeout},
            "response": {"status": resp.status_code, "text": resp.text, "headers": dict(resp.headers)},
        })
        return resp


EXP1, EXP2, EXP3, EXPF = "2026-12-10", "2026-12-17", "2026-12-24", "2026-12-31"

INDEX_CSV = ("EXCH,SEGMENT,SECURITY_ID\nNSE,NIFTY 50,40000001\nNSE,NIFTY BANK,40000003\nNSE,India VIX,40000107\n"
             "BSE,SENSEX,40000006\n")
EQUITY_CSV = ("EXCH,SEGMENT,SECURITY_ID,TRADING_SYMBOL,SYMBOL_NAME\n"
              "NSE,E,2885,RELIANCE,RELIANCE INDUSTRIES LTD\n"
              "NSE,E,11536,TCS,TATA CONSULTANCY SERVICES LTD\n"
              "BSE,E,500325,RELIANCE,RELIANCE INDUSTRIES LTD\n"
              ",E,,NOID,NO ID\n")


def fno_csv():
    lines = ["EXCH,SEGMENT,SECURITY_ID,INSTRUMENT_NAME,EXPIRY_CODE,TRADING_SYMBOL,STRIKE_PRICE,OPTION_TYPE"]
    sid = 50000
    for exp in (EXP1, EXP2, EXP3):
        for i in range(-4, 5):
            strike = 24000 + i * 50
            lines.append(f"NSE,D,{sid},OPTIDX,{exp},NIFTY-{exp}-{strike}-CE,{strike},CE")
            lines.append(f"NSE,D,{sid + 1},OPTIDX,{exp},NIFTY-{exp}-{strike}-PE,{strike},PE")
            sid += 2
    lines.append(f"NSE,D,60000,FUTIDX,{EXPF},NIFTY-Dec2026-FUT,,")
    lines.append("NSE,D,60001,FUTIDX,2026-11-26,NIFTY-Nov2026-FUT,,")            # already expired
    lines.append("NSE,D,60002,OPTIDX,,NIFTY26DEC2424100CE,,")                   # old-style symbol
    lines.append("NSE,D,60003,OPTIDX,24 Dec 2026,BANKNIFTY-24DEC-52000-PE,52000,PE")
    lines.append("NSE,D,60004,OPTIDX,12/31/2026 14:30,BANKNIFTY-31DEC-52000-CE,52000,")
    lines.append("BSE,D,70000,OPTIDX,31-Dec-2026,SENSEX-31DEC-85000-CE,85000,CE")
    lines.append("NSE,D,60005,OPTIDX,2026-01-29,NIFTY-OLD-23000-CE,23000,CE")   # past expiry
    return "\n".join(lines) + "\n"


def chain_payload(expiry, spot):
    """Three shapes of the option-chain answer."""
    if expiry == EXP1:
        strikes = {}
        sid = 50000
        for i in range(-4, 5):
            strike = 24000 + i * 50
            strikes[str(strike)] = {
                "ce": {"security_id": str(sid), "last_price": max(5.0, 24050 - strike + 60.25), "top_bid_price": 59.0,
                       "top_ask_price": 61.0, "oi": 100000 + i, "volume": 50000, "iv": 13.5, "top_bid_quantity": 750},
                "pe": {"security_id": str(sid + 1), "last_price": max(5.0, strike - 24050 + 60.5), "top_bid_price": "",
                       "oi": None, "volume": "45000", "iv": 0.14},
            }
            sid += 2
        return {"status": "success", "data": {"underlying_ltp": spot, "expiry": expiry, "strikes": strikes}}
    if expiry == EXP2:
        rows = []
        for i in range(-2, 3):
            strike = 24000 + i * 50
            rows.append({"strike_price": strike, "option_type": "CE", "ltp": f"{120.5 - i * 20}", "bid": 120.0 - i * 20,
                         "ask": 121.0 - i * 20, "open_interest": 90000, "implied_volatility": 14.2})
            rows.append({"strike_price": str(strike), "OPTION_TYPE": "put", "last_price": 118.0 + i * 20,
                         "oi": "88000", "iv": "15.1", "SECURITY_ID": f"X{i}"})
        rows.append({"strike_price": 24500, "option_type": "FUT", "ltp": 1})
        rows.append("not a row")
        return {"spot_price": spot + 1, "futures": 24110.5, "option_chain": rows}
    chain = [{"strike": 24000 + i * 100, "CE": {"ltp": 80.0 + i, "iv": 2.5}, "PE": {"ltp": 70.0 - i, "iv": 0}}
             for i in (-1, 0, 1)]
    chain.append({"strike": "abc", "CE": {"ltp": 1.0}})
    return {"data": {"underlying_ltp": spot + 2, "vix": 14.9, "chain": chain}}


QUOTES = {
    "NSE_2885": {"live_price": 2955.5, "prev_close": 2920.0, "bid_price": 2955.0, "ask_price": 2956.0, "volume": 123456,
                 "market_depth": {"NSE_2885": {"depth": [{"buy": {"price": 2954.9}, "sell": {"price": 2956.1}}]}}},
    "NSE_11536": {"live_price": 3400.0, "previous_close": 3390.0, "day_high": 3410.0, "day_low": 3380.0,
                  "market_depth": {"other": {"depth": [{"buy": {"price": 3399.5}, "sell": {"price": 3400.5}}]}}},
    "NIDX_40000001": {"live_price": 24060.0, "prev_close": 23980.0, "day_open": 24000.0, "day_high": 24100.0,
                      "day_low": 23950.0},
    "NIDX_40000003": {"live_price": 52000.0, "prev_close": 51800.0},
    "BIDX_40000006": {"live_price": 84000.0, "previous_close_price": 83647.5, "open": 83700.0, "high": 84100.0,
                      "low": 83600.0},
    "NIDX_40000107": {"live_price": 15.4},
    "NFO_60000": {"ltp": 24120.25},
}


def indstocks_route(spot=24050.0, quotes=QUOTES):
    def route(url, params):
        if url.endswith("/market/instruments"):
            src = params.get("source")
            text = {"index": INDEX_CSV, "equity": EQUITY_CSV, "fno": fno_csv()}.get(src)
            return FakeResp(200, text=text) if text else FakeResp(404, text="no such source")
        if url.endswith("/market/option-chain"):
            return FakeResp(200, json_data=chain_payload(params.get("expiry"), spot))
        if url.endswith("/market/quotes/ltp") or url.endswith("/market/quotes/full"):
            codes = str(params.get("scrip-codes", "")).split(",")
            data = {c: quotes[c] for c in codes if c in quotes}
            if url.endswith("/ltp"):
                data = {c: {"live_price": v.get("live_price", v.get("ltp"))} for c, v in data.items()}
            return FakeResp(200, json_data={"status": "success", "data": data})
        if "/market/historical/5minute" in url:
            candles = [{"ts": 2, "o": 51900.0, "h": 52100.0, "l": 51850.0, "c": 52000.0},
                       {"ts": 1, "o": 51850.0, "h": 51950.0, "l": 51800.0, "c": 51900.0}]
            return FakeResp(200, json_data={"data": {"NIDX_40000003": {"candles": candles}}})
        return FakeResp(404, text="not found")
    return route


def make_feed(tmp, clock, route, token="valid-token-xyz", **kw):
    holder = {}
    rec = Recorder(route, lambda: holder["feed"].token if "feed" in holder else token)
    feed = IndstocksFeed(token=token, token_set_at=kw.pop("token_set_at", clock.now), cache_dir=tmp, cfg=cfg,
                         http_get=rec, auto_stream=False, **kw)
    holder["feed"] = feed
    return feed, rec


def indstocks_scenarios():
    out = {}
    now = at(date(2026, 12, 4), 10, 30)          # a Friday
    clock = Clock(now, 1796361000.5)
    install_clock(clock)

    # 1. search, quotes, chain snapshots, stream ticks overlaid
    with tempfile.TemporaryDirectory() as tmp:
        feed, rec = make_feed(tmp, clock, indstocks_route())
        res = []
        hits = {}
        for q in ("RELIANCE", "NIFTY 50", "NIFTY 24000 CE", "tcs", "BANKNIFTY", "ZZZ", "", "NIFTY 24100"):
            r = attempt(lambda: feed.search_instruments(q, limit=5))
            hits[q] = r.get("ok")
            res.append({"op": "search", "query": q, "result": r})
        res.append({"op": "available_expiries", "result": attempt(lambda: feed.available_expiries(now))})
        eq = feed.search_instruments("RELIANCE", limit=5)[0]
        res.append({"op": "quote_hit", "result": attempt(lambda: feed.fetch_quote(eq))})
        res.append({"op": "frame", "result": attempt(lambda: feed.fetch_frame(now).to_record())})
        ce = feed.search_instruments("NIFTY 24000 CE", limit=5)[0]
        for raw in (
            json.dumps(json.dumps({"instrument": "2885", "timestamp": 1796360999000,
                                   "data": {"close": 2962.0, "prev_close": 2920.0}})),
            json.dumps({"instrument": "40000001", "data": {"close": 24088.0, "prev_close": 24000.0, "high": 24120.0}}),
            json.dumps({"instrument": "40000107", "data": {"ltp": "15.65"}}),
            json.dumps({"instrument": ce["id"], "data": {"close": 148.25, "bid": 148.0, "ask": 148.5, "iv": 12.0,
                                                         "oi": 5000, "bid_qty": 0}}),
            json.dumps({"instrument": "60000", "data": {"last_price": 24130.0}}),
            json.dumps({"instrument": "2885", "data": {"volume": 77}}),       # keeps the last price
            json.dumps({"data": {"ltp": 1}}),                                  # no instrument
            json.dumps({"instrument": "1", "data": [1, 2]}),                   # data not an object
            "not json", json.dumps([1, 2]), json.dumps({}),
        ):
            feed._handle_ws_raw(raw)
        res.append({"op": "ticks", "result": clean(feed.live_ticks())})
        res.append({"op": "quote_stream", "result": attempt(lambda: feed.fetch_quote(eq))})
        res.append({"op": "quote_code", "result": attempt(lambda: feed.fetch_quote("NSE:11536"))})
        res.append({"op": "quote_unknown", "result": attempt(lambda: feed.fetch_quote("NSE_99999"))})
        feed.extra_expiries = {date.fromisoformat(EXP3), date(2027, 1, 7)}
        res.append({"op": "frame_extra", "result": attempt(lambda: feed.fetch_frame(now).to_record())})
        res.append({"op": "day_bar", "result": attempt(feed.fetch_day_bar)})
        res.append({"op": "indices", "result": attempt(feed.fetch_indices)})
        res.append({"op": "watched", "result": sorted(feed._watched)})
        res.append({"op": "status", "result": clean(feed.status())})
        out["chain"] = {"now": now.isoformat(), "wall": clock.wall, "calls": rec.calls, "results": res,
                        "sleeps": clock.sleeps}
        clock.sleeps = []

    # 2. a rejected token
    with tempfile.TemporaryDirectory() as tmp:
        route = lambda url, params: FakeResp(401, text="expired")  # noqa: E731
        feed, rec = make_feed(tmp, clock, route, token="bad-token")
        res = [{"op": "ensure", "result": attempt(feed.ensure_instruments)},
               {"op": "status", "result": clean(feed.status())},
               {"op": "quote", "result": attempt(lambda: feed.fetch_quote("NSE:2885"))},
               {"op": "set_token", "result": attempt(lambda: feed.set_token("fresh-token-123", start_stream=False))},
               {"op": "status2", "result": clean(feed.status())}]
        out["rejected"] = {"calls": rec.calls, "results": res}

    # 3. rate limits and failures
    with tempfile.TemporaryDirectory() as tmp:
        script = [FakeResp(429, text="slow down", headers={"Retry-After": "2"}), FakeResp(429, text="again"),
                  FakeResp(200, json_data={"data": {"NIDX_40000001": QUOTES["NIDX_40000001"],
                                                    "NIDX_40000107": {"ltp": 15.2}}}),
                  FakeResp(429, text="a", headers={"Retry-After": "30"}), FakeResp(429, text="b", headers={"Retry-After": "x"}),
                  FakeResp(429, text="c"), FakeResp(429, text="d"),
                  FakeResp(500, text="E" * 250),
                  FakeResp(200, json_data={"data": {"NIDX_40000001": {"live_price": 1.0, "day_open": 2.0, "day_high": 3.0,
                                                                      "day_low": 0.5}}}),
                  FakeResp(200, json_data={"data": {"NIDX_40000001": {"live_price": 5.0, "day_open": 2.0, "day_high": 3.0,
                                                                      "day_low": 0.5}}})]
        it = iter(script)
        feed, rec = make_feed(tmp, clock, lambda url, params: next(it))
        res = [{"op": "day_bar_after_429", "result": attempt(feed.fetch_day_bar)},
               {"op": "day_bar_429s", "result": attempt(feed.fetch_day_bar)},
               {"op": "day_bar_500", "result": attempt(feed.fetch_day_bar)},
               {"op": "day_bar_ok", "result": attempt(feed.fetch_day_bar)},
               {"op": "day_bar_outside", "result": attempt(feed.fetch_day_bar)}]
        out["limits"] = {"calls": rec.calls, "results": res, "sleeps": clock.sleeps}
        clock.sleeps = []

    # 4. the index strip: day figures from the quote, else from today's candles (asked once a minute)
    clock.now = at(date(2026, 12, 11), 11, 0)
    with tempfile.TemporaryDirectory() as tmp:
        quotes = {"NIDX_40000001": {"live_price": 25900.0, "prev_close": 25719.45, "day_open": 25800.0,
                                    "day_high": 25950.0, "day_low": 25750.0},
                  "NIDX_40000003": {"live_price": 64000.0, "prev_close": 63518.4},
                  "BIDX_40000006": {"live_price": 84000.0, "prev_close": 83647.5}}
        feed, rec = make_feed(tmp, clock, indstocks_route(quotes=quotes), token="t")
        res = [{"op": "indices", "result": attempt(feed.fetch_indices)}]
        feed._handle_ws_raw(json.dumps({"instrument": "40000006", "data": {"ltp": 84100.0, "high": 84200.0, "low": 83500.0,
                                                                         "prev_close": 0}}))
        res.append({"op": "indices_cached", "result": attempt(feed.fetch_indices)})
        out["indices"] = {"now": clock.now.isoformat(), "calls": rec.calls, "results": res}
    clock.now = at(date(2026, 12, 11), 9, 0)
    with tempfile.TemporaryDirectory() as tmp:
        feed, rec = make_feed(tmp, clock, indstocks_route(quotes={}), token="t")
        out["indices_early"] = {"now": clock.now.isoformat(), "calls": rec.calls,
                                "results": [{"op": "indices", "result": attempt(feed.fetch_indices)}]}
        out["indices_early"]["calls"] = rec.calls

    # 5. the token's life
    clock.now = now
    with tempfile.TemporaryDirectory() as tmp:
        exp = int((now + timedelta(hours=1)).timestamp())
        def b64(d):
            return base64.urlsafe_b64encode(json.dumps(d).encode()).decode().rstrip("=")
        jwt = f"{b64({'alg': 'none'})}.{b64({'exp': exp, 'sub': 'x'})}.sig"
        rec = Recorder(indstocks_route(), lambda: "")
        feed = IndstocksFeed(token=None, cache_dir=tmp, cfg=cfg, http_get=rec, auto_stream=False)
        res = [{"op": "status_missing", "result": clean(feed.status())},
               {"op": "frame_missing", "result": attempt(lambda: feed.fetch_frame(now).to_record())},
               {"op": "empty", "result": attempt(lambda: feed.set_token("   "))},
               {"op": "jwt", "result": attempt(lambda: feed.set_token(jwt, set_at=now, start_stream=False))},
               {"op": "status_jwt", "result": clean(feed.status())},
               {"op": "token_status_later", "result": feed.token_status(now + timedelta(hours=2))},
               {"op": "short", "result": attempt(lambda: feed.set_token(" abc ", set_at=at(date(2026, 12, 4), 6, 59),
                                                                       start_stream=False))},
               {"op": "status_short", "result": clean(feed.status())},
               {"op": "token_status_7am", "result": feed.token_status(at(date(2026, 12, 4), 7, 0))},
               {"op": "frame_expired", "result": attempt(lambda: feed.fetch_frame(at(date(2026, 12, 4), 7, 0)).to_record())}]
        out["token"] = {"jwt": jwt, "calls": rec.calls, "results": res}
    return out


# ---- pure helpers -----------------------------------------------------------------------------------------------

def helper_cases():
    ws = [json.dumps({"instrument": "1", "data": {}}), json.dumps(json.dumps({"a": 1})), "[1]", '"text"', "{bad",
          json.dumps(json.dumps([1])), '{"x": NaN}']
    expiries = ["10 Dec 2026", "10 DEC 2026", "12/10/2026 14:30", "12/10/2026 14:30:15", "12/10/2026",
                "2026-12-10 15:30:00", "2026-12-10", "10-Dec-2026", "10-December-2026", "2026-12-10T15:30:00",
                "20261210", "garbage", "", "  2026-12-10  ", "1-Jan-2027", "31-Feb-2026", "2026-12-10xyz",
                "1/2/2027", "10  Dec   2026", "10-sept-2026", "10-Sep-2026", "Dec 10 2026"]
    ivs = [None, "", "abc", 0, -1, 0.15, 3.0, 3.01, 13.5, "14.25", True]
    prefixes = ["NIFTY 50", "NIFTY-2026", "BANKNIFTY24DEC", " sensex ", "M&M", "123"]
    resets = [at(date(2026, 12, 4), 6, 15), at(date(2026, 12, 4), 7, 0), at(date(2026, 12, 4), 10, 30),
              datetime(2026, 12, 4, 2, 0)]
    exp = int(at(date(2026, 12, 5), 3, 0).timestamp())

    def tok(payload):
        return "h." + base64.urlsafe_b64encode(json.dumps(payload).encode()).decode().rstrip("=") + ".s"
    jwts = [tok({"exp": exp}), tok({"exp": exp + 0.5}), tok({"exp": "1"}), tok({"exp": 0}), tok({"a": 1}),
            "a.b", "a.!!!.c", tok([1])]
    header = ["EXCH", "SEGMENT", "SECURITY_ID", "TRADING_SYMBOL", "SYMBOL_NAME", "EXPIRY_CODE", "STRIKE_PRICE",
              "OPTION_TYPE", "INSTRUMENT_TYPE", "CUSTOM_SYMBOL"]
    rows = [
        ("index", ["NSE", "NIFTY 50", "40000001", "", "", "", "", "", "", ""]),
        ("index", ["BSE", "SENSEX", "40000006", "", "S&P BSE SENSEX", "", "", "", "", ""]),
        ("index", ["", "", "40000099", "", "", "", "", "", "", ""]),
        ("index", ["nse", "India VIX", " 40000107 ", "INDIAVIX", "", "", "", "", "", ""]),
        ("equity", ["NSE", "E", "2885", "reliance", "Reliance Ind", "", "", "", "", ""]),
        ("equity", ["BSE", "E", "500325", "RELIANCE", "", "", "", "", "", "RELIANCE BSE"]),
        ("equity", ["NSE", "E", "", "X", "", "", "", "", "", ""]),
        ("fno", ["NSE", "D", "50000", "NIFTY-2026-12-10-24000-CE", "", "2026-12-10", "24000", "CE", "", ""]),
        ("fno", ["NSE", "D", "50001", "NIFTY-2026-12-10-24000-PE", "", "10 Dec 2026", "24000.5", "", "", ""]),
        ("fno", ["NSE", "D", "50002", "NIFTY26DEC2424100CE", "", "", "", "", "", ""]),
        ("fno", ["NSE", "D", "50003", "NIFTY26XYZ2424100PE", "", "", "", "", "", ""]),
        ("fno", ["NSE", "D", "50004", "NIFTY-FUT", "", "2026-12-31", "0", "", "futidx", ""]),
        ("fno", ["BSE", "D", "70000", "SENSEX-31DEC-85000-CE", "", "31-Dec-2026", "85000", "ce", "", ""]),
        ("fno", ["NSE", "D", "50005", "BANKNIFTY 52000 PE", "", "12/31/2026", "-5", "PE", "", "BNF PE"]),
        ("fno", ["NSE", "D", "50006", "NIFTY26DEC24100.5CE", "", "", "", "", "", ""]),
    ]
    return {
        "ws": [{"raw": r, "result": clean(feeds.parse_ws_message(r))} for r in ws],
        "expiry": [{"text": t, "result": clean(feeds._parse_expiry(t))} for t in expiries],
        "iv": [{"raw": r, "result": clean(feeds._normalize_iv(r))} for r in ivs],
        "prefix": [{"symbol": s, "result": feeds._underlying_prefix(s)} for s in prefixes],
        "reset": [{"at": d.isoformat(), "result": feeds.next_daily_reset(d, cfg=cfg).isoformat()} for d in resets],
        "jwt": [{"token": t, "result": clean(feeds._decode_jwt_exp(t, cfg))} for t in jwts],
        "rows": {"header": header,
                 "cases": [{"source": s, "values": v, "result": clean(feeds._parse_instrument_row(dict(zip(header, v)), s))}
                           for s, v in rows]},
        "brokers": clean(feeds.available_brokers()),
        "create": [{"broker": b, "result": attempt(lambda b=b: feeds.create_broker_feed(b).name)}
                   for b in ("kite", "Alpha", " beta ", "zerodha", "")],
        "api_feed": attempt(lambda: feeds.create_broker_feed("kite").fetch_frame(at(date(2026, 12, 4), 10, 0))),
    }


# ---- Groww ------------------------------------------------------------------------------------------------------

SAMPLE_CSV = """exchange,exchange_token,trading_symbol,groww_symbol,name,instrument_type,segment,series,isin,underlying_symbol,underlying_exchange_token,expiry_date,strike_price,lot_size,tick_size,freeze_quantity,is_reserved,buy_allowed,sell_allowed
NSE,10001,NIFTY08DEC25750CE,NSE-NIFTY-08Dec26-25750-CE,NIFTY CE,CE,FNO,,,NIFTY,,2026-12-08,25750,75,0.05,1800,0,1,1
NSE,10002,NIFTY08DEC25750PE,NSE-NIFTY-08Dec26-25750-PE,NIFTY PE,PE,FNO,,,NIFTY,,2026-12-08,25750,75,0.05,1800,0,1,1
NSE,10003,NIFTY08DEC26050CE,NSE-NIFTY-08Dec26-26050-CE,NIFTY CE,CE,FNO,,,NIFTY,,2026-12-08,26050,75,0.05,1800,0,1,1
NSE,10004,NIFTY08DEC25450PE,NSE-NIFTY-08Dec26-25450-PE,NIFTY PE,PE,FNO,,,NIFTY,,2026-12-08,25450,75,0.05,1800,0,1,1
NSE,10005,NIFTY15DEC25500.5CE,,NIFTY CE,ce,fno,,,nifty,,15-12-2026,25500.456,,0.1,1800,0,1,1
NSE,10006,BANKNIFTY29DECFUT,,BN FUT,FUT,FNO,,,BANKNIFTY,,29-Dec-2026,,30,,1800,0,1,1
,10007,NIFTY22DEC25500PE,,NIFTY PE,PE,FNO,,,NIFTY,,2026-12-22 00:00:00,25500,x,y,1800,0,1,1
NSE,10008,RELIANCE,,REL,EQ,CASH,,,RELIANCE,,,,1,0.05,,0,1,1
NSE,10009,,,blank symbol,CE,FNO,,,NIFTY,,2026-12-08,25800,75,0.05,1800,0,1,1
NSE,10010,NIFTYBAD,,bad expiry,CE,FNO,,,NIFTY,,someday,25800,75,0.05,1800,0,1,1
"""


class GrowwRecorder:
    def __init__(self, route, token_of):
        self.route = route
        self.token_of = token_of
        self.calls = []

    def __call__(self, method, url, *, headers=None, params=None, json_body=None, timeout=15.0):
        status, data = self.route(method, url, json_body)
        tok = self.token_of()
        hdrs = dict(headers or {})
        if tok and hdrs.get("Authorization") == f"Bearer {tok}":
            hdrs["Authorization"] = "Bearer <token>"
        self.calls.append({"request": {"method": method, "url": url, "headers": hdrs, "params": params,
                                       "json_body": json_body, "timeout": timeout},
                           "response": {"status": status, "data": data}})
        return status, data


def groww_route(state):
    orders = state.setdefault("orders", [])

    def route(method, url, body):
        if url.endswith("/token/api/access"):
            return state.get("token_reply", (200, {"status": "SUCCESS", "payload": {"token": " groww-tok-exchanged "}}))
        if url.endswith("/margins/detail/user"):
            return state.get("user_margin", (200, {"status": "SUCCESS", "payload": {
                "clear_cash": 125000.0, "fno_margin_details": {"option_sell_balance_available": 125000.0,
                                                               "option_buy_balance_available": "99000.5"}}}))
        if url.endswith("/margins/detail/orders"):
            return state.get("required", (200, {"status": "SUCCESS", "payload": {"total_requirement": 91534.0}}))
        if url.endswith("/order/create"):
            if state.get("fail") == body.get("transaction_type"):
                return 400, {"status": "FAILURE", "error": {"message": f"Insufficient funds for {body['transaction_type']}"}}
            oid = f"GMK{len(orders) + 1:06d}"
            orders.append(dict(body, groww_order_id=oid))
            return 200, {"status": "SUCCESS", "payload": {"groww_order_id": oid, "order_status": "OPEN"}}
        if url.endswith("/order/modify") or url.endswith("/order/cancel"):
            return 200, {"status": "SUCCESS", "payload": {"groww_order_id": body["groww_order_id"]}}
        if url.endswith("/order/list"):
            return state.get("order_list", (200, {"status": "SUCCESS", "payload": {"order_list": orders}}))
        if "/order/detail/" in url:
            return 200, {"status": "SUCCESS", "payload": ["not", "a", "dict"]}
        if url.endswith("/positions/user"):
            return state.get("positions", (200, {"payload": [{"trading_symbol": "NIFTY08DEC25750CE", "quantity": -75}]}))
        if url.endswith("/holdings/user"):
            return state.get("holdings", (200, {"status": "SUCCESS", "payload": {"holdings": [{"trading_symbol": "INFY"}]}}))
        return 404, {"status": "FAILURE", "message": "not found"}
    return route


def groww_scenarios():
    out = {}
    now = at(date(2026, 12, 4), 10, 30)
    wall = 1796361000.25
    groww.now_local = lambda cfg=None: now
    groww.time = types.SimpleNamespace(time=lambda: wall)

    def trader_with(state, tmp, **kw):
        holder = {}
        rec = GrowwRecorder(groww_route(state), lambda: holder["t"]._access_token if "t" in holder else "")
        texts = []

        def get_text(url):
            texts.append(url)
            return state.get("csv", SAMPLE_CSV)
        t = groww.GrowwTrader(cache_dir=Path(tmp) / "inst", cfg=cfg, http_request=rec, http_get_text=get_text, **kw)
        holder["t"] = t
        return t, rec, texts

    helpers = {
        "checksum": [groww.generate_checksum(s, ts) for s, ts in (("sec", "1700000000"), ("", ""), ("ü", "1"))],
        "extract": [groww._extract_error(d, "fb") for d in (
            {"error": {"message": "m", "code": "c"}}, {"error": {"code": 7}}, {"error": {}}, {"error": "plain"},
            {"error": ""}, {"message": "msg"}, {"errorMessage": "em"}, {"detail": {"x": 1}}, {"message": ""}, {})],
        "mask": [groww._mask_token(t) for t in ("", "  ", "abc", "abcdefghij", "abcdefghijk", " tok-1234567890 ")],
        "expiry_at": [groww._next_daily_expiry(d, cfg).isoformat() for d in (
            at(date(2026, 12, 4), 5, 59), at(date(2026, 12, 4), 6, 0), at(date(2026, 12, 4), 23, 0))],
        "csv_expiry": [clean(groww._parse_csv_expiry(t)) for t in (
            "2026-12-08", "08-12-2026", "08-Dec-2026", "2026-12-08 15:30:00", "2026-12-08T15:30", "x", "")],
        "kind": [attempt(lambda k=k: groww._kind_to_option_type(k)) for k in ("U", " ce ", "put", "lower", "X", None)],
        "side": [attempt(lambda s=s: groww._side_to_txn(s)) for s in (1, "1", "direct", "BUY", -1, "-1", "inverse",
                                                                     "sell", 1.0, True, 0, "Buy", None)],
    }
    out["helpers"] = helpers

    with tempfile.TemporaryDirectory() as tmp:
        # token exchange
        res = []
        st = {}
        t, rec, texts = trader_with(st, tmp, api_key=" key-1 ", api_secret="sec-1")
        res.append({"op": "status", "result": clean(t.status())})
        res.append({"op": "token", "result": t._access_token})
        for reply in ((401, {"error": {"message": "bad key"}}), (200, {"status": "failure", "message": "nope"}),
                      (500, {}), (200, {"status": "SUCCESS", "payload": {}}), (200, {"access_token": 12345})):
            st["token_reply"] = reply
            res.append({"op": "refresh", "reply": reply, "result": attempt(t.refresh_access_token)})
        res.append({"op": "missing_secret", "result": attempt(lambda: groww.request_access_token("k", " ", http_request=rec))})
        out["token"] = {"calls": rec.calls, "results": res, "wall": wall, "now": now.isoformat()}

    with tempfile.TemporaryDirectory() as tmp:
        st = {}
        t, rec, texts = trader_with(st, tmp, access_token="tok-live", token_set_at=at(date(2026, 12, 4), 9, 0))
        res = []
        idx = t.ensure_instruments()
        res.append({"op": "index", "result": sorted(
            [[k[0], k[1].isoformat(), k[2], k[3], v] for k, v in idx.items()], key=lambda r: (r[0], r[1], r[2], r[3]))})
        res.append({"op": "status", "result": clean(t.status())})
        for args in ({"expiry": "2026-12-08", "strike": 25750, "kind": "U"},
                     {"expiry": "2026-12-15T00:00", "strike": 25500.456, "kind": "ce", "underlying": " nifty "},
                     {"expiry": "2026-12-08", "strike": 25750.001, "kind": "L"},
                     {"expiry": "2026-12-08", "strike": 25751, "kind": "L"},
                     {"expiry": "2026-12-08", "strike": 1, "kind": "U", "trading_symbol": " MYSYM "},
                     {"expiry": "bad", "strike": 1, "kind": "U"},
                     {"expiry": "2026-12-08", "strike": 25750, "kind": "Z"}):
            res.append({"op": "resolve", "args": args, "result": attempt(
                lambda a=args: t.resolve_fno_contract(underlying=a.get("underlying", "NIFTY"), expiry=a["expiry"],
                                                      strike=a["strike"], kind=a["kind"],
                                                      trading_symbol=a.get("trading_symbol")))})
        legs = [
            {"side": "inverse", "kind": "U", "strike": 25750, "expiry": "2026-12-08", "units": 1, "entry": 155.0},
            {"side": "inverse", "kind": "L", "strike": 25750, "expiry": "2026-12-08", "units": "2", "entry": 156.45},
            {"side": "direct", "kind": "U", "strike": 26050, "expiry": "2026-12-08", "units": 1.7, "entry": 46.6},
            {"action": "BUY", "kind": "L", "strike": "25450", "expiry": "2026-12-08", "units": 0, "entry": "54.25"},
        ]
        res.append({"op": "prepare_market", "result": attempt(lambda: t.prepare_basket_orders(legs))})
        res.append({"op": "prepare_limit", "result": attempt(lambda: t.prepare_basket_orders(
            legs, order_type="limit", product=" mis ", limit_buffer_pct=2.5, unit_multiple=50))})
        res.append({"op": "prepare_limit_noentry", "result": attempt(lambda: t.prepare_basket_orders(
            [dict(legs[0], entry=None)], order_type="LIMIT"))})
        res.append({"op": "prepare_badside", "result": attempt(lambda: t.prepare_basket_orders([dict(legs[0], side="up")]))})
        res.append({"op": "prepare_empty", "result": attempt(lambda: t.prepare_basket_orders([]))})
        res.append({"op": "preview_ok", "result": attempt(lambda: t.preview_basket(legs))})
        res.append({"op": "preview_limit", "result": attempt(lambda: t.preview_basket(legs, order_type="LIMIT",
                                                                                      limit_buffer_pct=1.0))})
        st["user_margin"] = (200, {"status": "SUCCESS", "payload": {"clear_cash": 10000.0,
                                                                    "fno_margin_details": {"option_sell_balance_available": 10000.0}}})
        res.append({"op": "preview_short", "result": attempt(lambda: t.preview_basket(legs[:3]))})
        st["required"] = (200, {"payload": {"span_required": 50000, "exposure_required": "20000.5",
                                            "option_buy_premium": None, "brokerage_and_charges": 40}})
        st["user_margin"] = (200, {"payload": {"clear_cash": "75000", "fno_margin_details": "n/a"}})
        res.append({"op": "preview_parts", "result": attempt(lambda: t.preview_basket([legs[2], legs[3]]))})
        st["required"] = (500, {"error": "margin service down"})
        res.append({"op": "preview_error", "result": attempt(lambda: t.preview_basket(legs[:1]))})
        st["required"] = (200, {"payload": [1, 2]})
        st["user_margin"] = (200, {"payload": []})
        res.append({"op": "preview_missing", "result": attempt(lambda: t.preview_basket(legs[:1]))})
        del st["required"], st["user_margin"]
        res.append({"op": "place_ok", "result": attempt(lambda: t.place_basket(legs))})
        st["fail"] = "BUY"
        res.append({"op": "place_buy_fails", "result": attempt(lambda: t.place_basket(legs))})
        st["fail"] = "SELL"
        res.append({"op": "place_sell_fails", "result": attempt(lambda: t.place_basket(legs, order_type="LIMIT"))})
        st.pop("fail")
        for kw in ({"trading_symbol": " X ", "quantity": 75, "transaction_type": " buy ", "order_type": "limit", "price": 10.126,
                    "trigger_price": 0, "validity": "", "exchange": "nse", "segment": "fno", "product": "nrml",
                    "order_reference_id": "REF-1234567890-ABCDEFGH"},
                   {"trading_symbol": "X", "quantity": 0, "transaction_type": "BUY"},
                   {"trading_symbol": "X", "quantity": 75, "transaction_type": "hold"},
                   {"trading_symbol": "X", "quantity": 75, "transaction_type": "SELL", "order_type": "STOP"},
                   {"trading_symbol": "X", "quantity": 75, "transaction_type": "SELL", "order_type": "LIMIT"},
                   {"trading_symbol": "X", "quantity": 75, "transaction_type": "SELL", "order_type": "SL", "price": 5},
                   {"trading_symbol": "X", "quantity": 75, "transaction_type": "SELL", "order_type": "SL-M",
                    "trigger_price": 4.444},
                   {"trading_symbol": "X", "quantity": 75, "transaction_type": "SELL", "price": float("nan")}):
            res.append({"op": "place_order", "args": clean(kw), "result": attempt(lambda kw=kw: t.place_order(**kw))})
        res.append({"op": "modify", "result": attempt(lambda: t.modify_order(" GMK1 ", quantity=150, price=11.111,
                                                                             trigger_price=10.0, order_type="sl"))})
        res.append({"op": "modify_min", "result": attempt(lambda: t.modify_order("GMK1", segment="", validity="ioc"))})
        res.append({"op": "modify_blank", "result": attempt(lambda: t.modify_order("  "))})
        res.append({"op": "cancel", "result": attempt(lambda: t.cancel_order("GMK2", segment="cash"))})
        res.append({"op": "detail", "result": attempt(lambda: t.order_detail("GMK2"))})
        res.append({"op": "square_off", "result": attempt(lambda: t.square_off_position(trading_symbol="X", quantity=-150))})
        res.append({"op": "square_off_zero", "result": attempt(lambda: t.square_off_position(trading_symbol="X", quantity=0))})
        res.append({"op": "orders", "result": attempt(t.list_orders)})
        st["positions"] = (200, {"payload": {"positions": "no"}})
        st["holdings"] = (502, {"message": "holdings down"})
        res.append({"op": "snapshot", "result": attempt(t.account_snapshot)})
        st["order_list"] = (401, {})
        res.append({"op": "snapshot_401", "result": attempt(t.account_snapshot)})
        res.append({"op": "status_after", "result": clean(t.status())})
        groww.now_local = lambda cfg=None: at(date(2026, 12, 5), 6, 0)
        res.append({"op": "expired", "result": attempt(t.list_holdings)})
        res.append({"op": "status_expired", "result": clean(t.status())})
        groww.now_local = lambda cfg=None: now
        t2 = groww.GrowwTrader(cache_dir=Path(tmp) / "inst", cfg=cfg, http_request=rec, http_get_text=lambda u: "")
        res.append({"op": "no_token", "result": attempt(t2.user_margin)})
        res.append({"op": "status_none", "result": clean(t2.status())})
        out["trading"] = {"calls": rec.calls, "texts": texts, "results": res, "wall": wall, "now": now.isoformat()}
    return out


# ---- session_store.backfill ---------------------------------------------------------------------------------------

def backfill_cases():
    cases = []
    old = dataclasses.replace(cfg)
    del old.__dict__["record_interval_minutes"]
    saved = dict(old.__dict__)
    holder = {"cfg": old}
    session_store.backfill(holder)
    cases.append({"saved": {"cfg": clean(saved)}, "fresh": {"cfg": clean(dict(cfg.__dict__))},
                  "result": {"cfg": clean(dict(old.__dict__))}})

    from optionselling.feeds import ManualFeed
    fresh = ManualFeed(24000.0, vix=12.0, futures=24100.0)
    gone = ManualFeed(23000.0)
    del gone.__dict__["futures"], gone.__dict__["vix"]
    saved = clean(dict(gone.__dict__))
    session_store.backfill(gone, fresh)
    cases.append({"saved": saved, "fresh": clean(dict(fresh.__dict__)), "result": clean(dict(gone.__dict__))})
    return cases


# ---- desk_merge ---------------------------------------------------------------------------------------------------

def sqlv(v):
    if v is None:
        return None
    if isinstance(v, bool):
        return {"int": int(v)}
    if isinstance(v, int):
        return {"int": v}
    if isinstance(v, float):
        return {"real": v}
    if isinstance(v, bytes):
        return {"blob": base64.b64encode(v).decode()}
    return {"text": v}


def table_rows(conn, table, cols):
    return [[sqlv(x) for x in r] for r in conn.execute(f"SELECT {', '.join(cols)} FROM {table} ORDER BY rowid")]


def insert_rows(conn, table, cols, rows):
    conn.executemany(f"INSERT INTO {table} ({', '.join(cols)}) VALUES ({', '.join('?' * len(cols))})", rows)
    conn.commit()


PHONE_TRADES = [
    ("R0001", 1796360000, "2026-12-04T09:20:00+05:30", "short_strangle", '[{"k": 1}]', 150.5, 300.0, 75.0, "calm",
     "open", None, None, None, None, None, None),
    ("R0002", 1796361000, "2026-12-04T09:36:40+05:30", "iron_fly", "[]", 99.0, None, None, None, "closed",
     1796362000, "2026-12-04T09:53:20+05:30", "target", 40.25, 1.5, "trend"),
    (7, 1796363000, "2026-12-04T10:10:00+05:30", "numbered", "[]", 1, 2, 3, None, "open", None, None, None, None,
     None, None),
]
PHONE_CHANGES = [("R0001", 1796360100, "2026-12-04T09:21:40+05:30", "sl", 300.0, 280.0, "tighten", "calm"),
                 ("R0002", 1796361100, "2026-12-04T09:38:20+05:30", "target", None, 50.0, None, None),
                 ("R0009", 1796361200, "x", "sl", 1.0, 2.0, "orphan", None)]
PHONE_JOURNAL = [(1796360000, "2026-12-04T09:20:00+05:30", "R0001", "open", "placed"),
                 (1796360500, "2026-12-04T09:28:20+05:30", None, "note", "no trade"),
                 (1796362000, "2026-12-04T09:53:20+05:30", "R0002", "close", None),
                 (1796363000, "2026-12-04T10:10:00+05:30", "7", "open", "int id")]
LAPTOP_TRADES = [("P-R0002", 1, "a", "s", "[]", None, None, None, None, "open", None, None, None, None, None, None),
                 ("R0001", 2, "b", "s", "[]", None, None, None, None, "open", None, None, None, None, None, None)]


def ns_position(pid, opened, status, **extra):
    return types.SimpleNamespace(trade_id=pid, opened_at=opened, status=status, **extra)


def merge_case():
    t1 = at(date(2026, 12, 4), 9, 20)
    t2 = at(date(2026, 12, 4), 9, 36, 40)
    t3 = at(date(2026, 12, 3), 14, 5)
    phone_positions = {"R0001": ns_position("R0001", t1, "open", title="Short strangle"),
                       "R0002": ns_position("R0002", t2, "closed", title="Iron fly"),
                       "R0003": ns_position("R0003", t3, "open", title="Reused id")}
    phone_actions = [{"ts": "2026-12-04T09:20:00+05:30", "trade_id": "R0001", "action": "open"},
                     {"ts": "2026-12-04T09:36:40+05:30", "trade_id": "R0002", "action": "open"},
                     {"ts": None, "trade_id": "R0003", "action": "open"},
                     {"ts": "2026-12-04T09:50:00+05:30", "trade_id": "R0009", "action": "x"}]
    older_positions = {"R0001": ns_position("R0001", t1, "open", title="same trade, older session"),
                       "R0004": ns_position("R0004", t3, "exited", title="only in the older session")}
    older_actions = [{"ts": "2026-12-03T14:05:00+05:30", "trade_id": "R0004", "action": "open"}]
    laptop_positions = {"P-R0003": ns_position("P-R0003", at(date(2026, 12, 2), 10, 0), "open", title="laptop's own"),
                        "P-R0002": ns_position("P-R0002", t2, "closed", title="imported before")}
    laptop_actions = [{"ts": "2026-12-04T11:00:00+05:30", "trade_id": "L1", "action": "open"}, {"trade_id": "L0"}]

    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        phone_store = TelemetryStore(tmp / "phone" / "desk.db", cfg)
        phone_store.conn.execute("PRAGMA foreign_keys=OFF")   # the orphan change row
        for table, cols, rows in (("sim_trades", desk_merge.TRADE_COLUMNS, PHONE_TRADES),
                                  ("sim_trade_changes", desk_merge.CHANGE_COLUMNS, PHONE_CHANGES),
                                  ("sim_journal", desk_merge.JOURNAL_COLUMNS, PHONE_JOURNAL)):
            insert_rows(phone_store.conn, table, cols, rows)
        db = desk_merge._db_bytes(phone_store.conn)
        (tmp / "exported.db").write_bytes(db)
        check = sqlite3.connect(tmp / "exported.db")
        exported = {t: table_rows(check, t, c) for t, c in (("sim_trades", desk_merge.TRADE_COLUMNS),
                                                           ("sim_trade_changes", desk_merge.CHANGE_COLUMNS),
                                                           ("sim_journal", desk_merge.JOURNAL_COLUMNS))}
        check.close()
        phone_sim = types.SimpleNamespace(store=phone_store, positions=phone_positions, actions=phone_actions, listeners=[])
        older_sim = types.SimpleNamespace(positions=older_positions, actions=older_actions)
        session = tmp / "phone" / "session.pickle"
        (tmp / "phone" / "session.pickle.set-aside-20261203-120000").write_bytes(
            pickle.dumps({"code": "old", "attrs": {"sim": older_sim}}))
        (tmp / "phone" / "session.pickle.set-aside-20261203-130000").write_bytes(b"not a pickle")
        (tmp / "phone" / "session.pickle.tmp").write_bytes(b"half written")
        phone = types.SimpleNamespace(lock=threading.RLock(), sim=phone_sim, session_path=session,
                                      db_path=str(tmp / "phone" / "desk.db"))
        bundle = desk_merge.export_bundle(phone, "phone")
        bundle = desk_merge.bundle_from_json(json.dumps(bundle))

        laptop_store = TelemetryStore(tmp / "laptop" / "desk.db", cfg)
        insert_rows(laptop_store.conn, "sim_trades", desk_merge.TRADE_COLUMNS, LAPTOP_TRADES)
        laptop_sim = types.SimpleNamespace(store=laptop_store, positions=dict(laptop_positions),
                                           actions=list(laptop_actions), listeners=[])
        laptop = types.SimpleNamespace(lock=threading.RLock(), sim=laptop_sim, dirty=False,
                                       session_path=None, db_path=str(tmp / "laptop" / "desk.db"))
        report = desk_merge.import_bundle(laptop, bundle, prefix="")
        after = {t: table_rows(laptop_store.conn, t, c) for t, c in (("sim_trades", desk_merge.TRADE_COLUMNS),
                                                                     ("sim_trade_changes", desk_merge.CHANGE_COLUMNS),
                                                                     ("sim_journal", desk_merge.JOURNAL_COLUMNS))}
        positions = {k: clean(vars(v)) for k, v in laptop_sim.positions.items()}
        again = desk_merge.import_bundle(laptop, bundle)
        phone_store.conn.close()
        laptop_store.conn.close()

    def pos_json(d):
        return {k: clean(vars(v)) for k, v in d.items()}

    decode = []
    for b in ("text", {"format": "x"}, {"format": desk_merge.FORMAT, "version": 2},
              {"format": desk_merge.FORMAT, "version": "1"}, {"format": desk_merge.FORMAT, "db": "abc"},
              {"format": desk_merge.FORMAT, "db": "a"}, {"format": desk_merge.FORMAT, "db": "QUJD"},
              {"format": desk_merge.FORMAT, "db": "QU JD\n"}, {"format": desk_merge.FORMAT, "db": "QUI="},
              {"format": desk_merge.FORMAT, "sims": [{"name": "x"}]},
              {"format": desk_merge.FORMAT, "sims": [{"data": "QUJD"}]}):
        decode.append({"bundle": b, "result": attempt(lambda b=b: [[base64.b64encode(x[0]).decode()],
                                                                   [[n, base64.b64encode(d).decode()] for n, d in x[1]]]
                                                      if (x := desk_merge._decode(b)) else None)})
    return {
        "phone_rows": {"sim_trades": [[sqlv(x) for x in r] for r in PHONE_TRADES],
                       "sim_trade_changes": [[sqlv(x) for x in r] for r in PHONE_CHANGES],
                       "sim_journal": [[sqlv(x) for x in r] for r in PHONE_JOURNAL]},
        "exported_rows": exported,
        "db": bundle["db"],
        "bundle_summary": bundle["summary"],
        "bundle_sim_names": [s["name"] for s in bundle["sims"]],
        "phone_sim": {"positions": pos_json(phone_positions), "actions": phone_actions},
        "older_sim": {"positions": pos_json(older_positions), "actions": older_actions},
        "laptop_rows": {"sim_trades": [[sqlv(x) for x in r] for r in LAPTOP_TRADES]},
        "laptop_sim": {"positions": pos_json(laptop_positions), "actions": laptop_actions},
        "report": report,
        "after_rows": after,
        "after_positions": positions,
        "after_actions": clean(laptop_sim.actions),
        "again": again,
        "decode": decode,
        "too_large": attempt(lambda: desk_merge.bundle_from_json("x" * (desk_merge.MAX_IMPORT_BYTES + 1))),
    }


def main():
    out_path = Path(sys.argv[1]) if len(sys.argv) > 1 else DATA / "feeds.json"
    golden = {
        "synthetic": synthetic_cases(),
        "helpers": helper_cases(),
        "indstocks": indstocks_scenarios(),
        "groww": groww_scenarios(),
        "backfill": backfill_cases(),
        "merge": merge_case(),
    }
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(clean(golden), indent=None, separators=(",", ":"), allow_nan=False))
    print(f"wrote {out_path} ({out_path.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
