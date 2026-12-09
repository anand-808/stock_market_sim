# #!/usr/bin/env python3
# """
# Indstocks probe, version 2: the real Nifty option chain test.

# What changed after the first run:
#   * The option chain endpoint is LIVE: GET /market/option chain, with exchange,
#     segment, underlying-scrip (bare SECURITY_ID of the UNDERLYING, from the instruments
#     file), expiry (YYYY-MM-DD) and optional strike_count.
#   * Nifty's index SECURITY_ID in the docs is 40000001 (not 26000).
#   * Option contracts: REST code NFO_<id>, WebSocket code NFO:<id>.
#   * WebSocket messages arrive as a JSON string inside a JSON string, so they are parsed twice.

# Setup:
#   pip install requests websocket-client
#   export INDSTOCKS_TOKEN='your token'      # Linux/macOS (keeps it out of this file)
#   (or paste it into TOKEN below, but then never share or commit this file)

# Run during market hours (9:15-15:30 IST):
#   python indstocks_probe2.py                # about 1 minute
#   python indstocks_probe2.py --freshness    # also polls the chain for 3 minutes

# Files written (none contain your token):
#   indstocks_probe2_report.json     <- paste this back into the chat
#   indstocks_chain_sample.json      <- paste this too (one raw option chain response)
#   indstocks_instruments_head.txt   <- first lines of the instruments files
#   indstocks_index.csv / indstocks_fno.csv  <- full instrument lists, kept locally
# """
# import argparse
# import csv
# import hashlib
# import io
# import json
# import os
# import re
# import sys
# import time
# from datetime import date, datetime
# from pathlib import Path

# import requests
# import websocket  # from the websocket-client package

# TOKEN = os.environ.get("INDSTOCKS_TOKEN", "")
# TOKEN ="REDACTED_TOKEN"
# BASE = "https://api.indstocks.com"
# WS_URL = "wss://ws-prices.indstocks.com/api/v1/ws/prices"
# NIFTY_INDEX_ID = "40000001"

# REPORT_FILE = Path("indstocks_probe2_report.json")
# CHAIN_SAMPLE_FILE = Path("indstocks_chain_sample.json")
# HEADS_FILE = Path("indstocks_instruments_head.txt")

# MONTHS = {m: i for i, m in enumerate(
#     ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"], 1)}
# OPT_RE = re.compile(r"^NIFTY(\d{2})([A-Z]{3})(\d{2})(\d+)(CE|PE)$")  # NIFTY<YYMMMDD><strike><CE|PE>

# report = {"run_at": datetime.now().isoformat(timespec="seconds"), "steps": {}}
# state = {}
# heads = []


# # ---------- helpers ----------
# def api_get(path, params=None):
#     t0 = time.time()
#     r = requests.get(BASE + path, headers={"Authorization": TOKEN}, params=params, timeout=30)
#     return r, round(time.time() - t0, 3)


# def run(name, fn, *args):
#     try:
#         out = fn(*args) or {}
#         report["steps"][name] = {"ok": True, **out}
#         print(f"[ OK ] {name}")
#     except Exception as exc:  # noqa: BLE001 - record every failure, keep going
#         report["steps"][name] = {"ok": False, "error": f"{type(exc).__name__}: {exc}"}
#         print(f"[FAIL] {name}: {exc}")


# def all_keys(obj, found=None, budget=None):
#     """Every dict key anywhere in a JSON structure (bounded)."""
#     found = set() if found is None else found
#     budget = [4000] if budget is None else budget
#     if budget[0] <= 0:
#         return found
#     budget[0] -= 1
#     if isinstance(obj, dict):
#         for k, v in obj.items():
#             found.add(str(k))
#             all_keys(v, found, budget)
#     elif isinstance(obj, list):
#         for v in obj[:50]:
#             all_keys(v, found, budget)
#     return found


# def has_any(keys, *names):
#     low = {k.lower() for k in keys}
#     return any(n in low for n in names)


# def field_flags(keys):
#     return {
#         "oi": has_any(keys, "oi", "open_interest", "openinterest"),
#         "oi_change": has_any(keys, "oich", "oi_change", "change_in_oi", "oi_day_change"),
#         "volume": has_any(keys, "volume", "vol", "volume_traded"),
#         "iv": has_any(keys, "iv", "implied_volatility"),
#         "delta": has_any(keys, "delta"), "gamma": has_any(keys, "gamma"),
#         "theta": has_any(keys, "theta"), "vega": has_any(keys, "vega"),
#         "bid_ask": has_any(keys, "bid", "ask", "bid_price", "ask_price", "buy", "sell"),
#     }


# def parse_msg(raw):
#     """Indstocks sends JSON inside a JSON string, so decode up to twice."""
#     try:
#         m = json.loads(raw)
#         if isinstance(m, str):
#             m = json.loads(m)
#         return m if isinstance(m, dict) else None
#     except (TypeError, ValueError):
#         return None


# EXPIRY_FORMATS = [
#     "%d %b %Y",                          # EXPIRY_CODE column, e.g. 29 Dec 2026 (unambiguous)
#     "%m/%d/%Y %H:%M", "%m/%d/%Y %H:%M:%S", "%m/%d/%Y",   # EXPIRY_DATE column, e.g. 12/29/2026 14:00
#     "%Y-%m-%d %H:%M:%S", "%Y-%m-%d", "%d-%b-%Y", "%d-%B-%Y",
# ]


# def parse_expiry(value):
#     v = str(value or "").strip()
#     for fmt in EXPIRY_FORMATS:
#         try:
#             return datetime.strptime(v, fmt).date()
#         except ValueError:
#             continue
#     return None


# def underlying_of(symbol):
#     """'NIFTY-Dec2026-25150-CE', 'NIFTY26DEC0925150CE' -> 'NIFTY'; 'BANKNIFTY...' stays different."""
#     return re.split(r"[-\s\d]", symbol.strip().upper(), maxsplit=1)[0]


# def read_contract(r):
#     """Build one NIFTY option contract from a row, from columns first, symbol as a fallback."""
#     sym = str(r.get("TRADING_SYMBOL", "")).strip().upper()
#     if underlying_of(sym) != "NIFTY":
#         return None
#     opt = str(r.get("OPTION_TYPE", "")).strip().upper()
#     if opt not in ("CE", "PE"):
#         m = re.search(r"(CE|PE)$", sym)
#         opt = m.group(1) if m else ""
#     if not opt:
#         return None
#     # EXPIRY_CODE ("29 Dec 2026") is unambiguous, so try it first, then EXPIRY_DATE ("12/29/2026 14:00")
#     exp = parse_expiry(r.get("EXPIRY_CODE")) or parse_expiry(r.get("EXPIRY_DATE"))
#     try:
#         strike = float(r.get("STRIKE_PRICE"))
#     except (TypeError, ValueError):
#         strike = None
#     m = OPT_RE.match(sym)  # old-style symbol NIFTY<YYMMMDD><strike><CE|PE> as a fallback
#     if m:
#         yy, mon, dd, k, _ = m.groups()
#         if exp is None and mon in MONTHS:
#             exp = date(2000 + int(yy), MONTHS[mon], int(dd))
#         if strike is None:
#             strike = float(k)
#     if exp is None or not strike or strike <= 0:
#         return None
#     return {"id": str(r.get("SECURITY_ID")).strip(), "expiry": exp,
#             "strike": strike, "type": opt, "symbol": sym}


# # ---------- steps ----------
# def load_instruments(source):
#     r, lat = api_get("/market/instruments", {"source": source})
#     if r.status_code != 200:
#         raise RuntimeError(f"instruments {source}: HTTP {r.status_code} {r.text[:200]}")
#     Path(f"indstocks_{source}.csv").write_text(r.text)
#     heads.append(f"=== source={source} ===\n" + "\n".join(r.text.splitlines()[:12]))
#     return list(csv.DictReader(io.StringIO(r.text))), lat


# def step_instruments():
#     idx_rows, lat1 = load_instruments("index")
#     fno_rows, lat2 = load_instruments("fno")
#     nifty = [r for r in idx_rows if str(r.get("SECURITY_ID", "")).strip() == NIFTY_INDEX_ID]
#     contracts = [c for c in (read_contract(r) for r in fno_rows) if c]
#     upcoming = sorted({c["expiry"] for c in contracts if c["expiry"] >= date.today()})
#     if not upcoming:
#         nifty_rows = [r for r in fno_rows
#                       if "NIFTY" in str(r.get("TRADING_SYMBOL", "")).upper()][:3]
#         raise RuntimeError(
#             f"parsed {len(contracts)} NIFTY option contracts but no upcoming expiry. "
#             f"Columns: {list(fno_rows[0].keys()) if fno_rows else []}. "
#             f"First NIFTY rows: {json.dumps(nifty_rows)[:900]}")
#     state["contracts"], state["expiry"] = contracts, upcoming[0]
#     return {
#         "index_rows": len(idx_rows), "fno_rows": len(fno_rows),
#         "index_columns": list(idx_rows[0].keys()) if idx_rows else [],
#         "fno_columns": list(fno_rows[0].keys()) if fno_rows else [],
#         "nifty_index_row": nifty[0] if nifty else "NOT FOUND in index file",
#         "nifty_option_contracts": len(contracts),
#         "next_expiries": [d.isoformat() for d in upcoming[:4]],
#         "download_latency_s": [lat1, lat2],
#     }


# def step_chain():
#     expiry = state["expiry"].isoformat()
#     params = {"exchange": "NSE", "segment": "INDEX", "underlying-scrip": NIFTY_INDEX_ID,
#               "expiry": expiry, "strike_count": 10}
#     r, lat = api_get("/market/option chain", params)
#     if r.status_code != 200:
#         raise RuntimeError(f"HTTP {r.status_code}: {r.text[:300]}")
#     data = r.json()
#     CHAIN_SAMPLE_FILE.write_text(json.dumps(data, indent=2)[:300000])
#     keys = all_keys(data)
#     spot = data.get("underlying_ltp") if isinstance(data, dict) else None
#     if spot is None and isinstance(data, dict) and isinstance(data.get("data"), dict):
#         spot = data["data"].get("underlying_ltp")
#     state["spot"] = float(spot) if spot else None
#     return {"expiry_used": expiry, "latency_s": lat, "underlying_ltp": spot,
#             "top_level_keys": sorted(data.keys()) if isinstance(data, dict) else "list",
#             "all_field_names": sorted(keys)[:80], "fields_present": field_flags(keys)}


# def step_freshness(minutes=3, every=20):
#     """Does the REST chain change between polls, or is it cached?"""
#     params = {"exchange": "NSE", "segment": "INDEX", "underlying-scrip": NIFTY_INDEX_ID,
#               "expiry": state["expiry"].isoformat(), "strike_count": 5}
#     last, polls, changes, lats = None, 0, 0, []
#     end = time.time() + minutes * 60
#     while time.time() < end:
#         r, lat = api_get("/market/option chain", params)
#         lats.append(lat)
#         sig = hashlib.md5(r.text.encode()).hexdigest()
#         polls += 1
#         changes += 1 if (last is not None and sig != last) else 0
#         last = sig
#         time.sleep(every)
#     return {"polls": polls, "polls_with_change": changes, "poll_every_s": every,
#             "avg_latency_s": round(sum(lats) / len(lats), 3)}


# def pick_contracts():
#     spot = state.get("spot")
#     exp = state["expiry"]
#     same = [c for c in state["contracts"] if c["expiry"] == exp]
#     if not spot:
#         spot = sorted(c["strike"] for c in same)[len(same) // 2]
#     near = sorted({c["strike"] for c in same}, key=lambda s: abs(s - spot))[:6]
#     return [c for c in same if c["strike"] in near]


# def step_option_quotes():
#     chosen = pick_contracts()
#     state["chosen"] = chosen
#     codes = ",".join(f"NFO_{c['id']}" for c in chosen)
#     r, lat = api_get("/market/quotes/full", {"scrip-codes": codes})
#     if r.status_code != 200:
#         raise RuntimeError(f"HTTP {r.status_code}: {r.text[:300]}")
#     data = r.json()
#     body = data.get("data", {}) if isinstance(data, dict) else {}
#     keys = all_keys(next(iter(body.values()), {})) if body else set()
#     return {"contracts_requested": len(chosen), "contracts_returned": len(body),
#             "errors": data.get("errors") if isinstance(data, dict) else None,
#             "latency_s": lat, "fields_present": field_flags(keys),
#             "all_field_names": sorted(keys)[:60],
#             "sample_quote": json.dumps(next(iter(body.values()), {}))[:1200]}


# def step_websocket(seconds):
#     chosen = state.get("chosen") or pick_contracts()
#     instruments = [f"NIDX:{NIFTY_INDEX_ID}"] + [f"NFO:{c['id']}" for c in chosen]
#     ws = websocket.create_connection(WS_URL, header=[f"Authorization: {TOKEN}"], timeout=10)
#     ws.send(json.dumps({"action": "subscribe", "mode": "quote", "instruments": instruments}))
#     ws.settimeout(5)
#     count, per_inst, data_keys, samples = 0, {}, set(), []
#     end = time.time() + seconds
#     while time.time() < end:
#         try:
#             raw = ws.recv()
#         except websocket.WebSocketTimeoutException:
#             continue
#         msg = parse_msg(raw)
#         count += 1
#         if msg:
#             inst = str(msg.get("instrument"))
#             per_inst[inst] = per_inst.get(inst, 0) + 1
#             if isinstance(msg.get("data"), dict):
#                 data_keys.update(msg["data"].keys())
#             if len(samples) < 3:
#                 samples.append(msg)
#     ws.close()
#     return {"instruments_subscribed": len(instruments), "instruments_with_ticks": len(per_inst),
#             "messages": count, "msgs_per_sec": round(count / seconds, 1),
#             "data_fields": sorted(data_keys), "fields_present": field_flags(data_keys),
#             "samples": samples,
#             "note": "No messages usually means the market is closed." if count == 0 else ""}


# # ---------- main ----------
# def main():
#     ap = argparse.ArgumentParser()
#     ap.add_argument("--seconds", type=int, default=30, help="WebSocket test length")
#     ap.add_argument("--freshness", action="store_true", help="also poll the chain for 3 minutes")
#     args = ap.parse_args()
#     if not TOKEN:
#         sys.exit("Set INDSTOCKS_TOKEN first (see the top of this file).")

#     run("instruments", step_instruments)
#     if "contracts" in state:
#         run("option_chain", step_chain)
#         run("option_contract_quotes", step_option_quotes)
#         if args.freshness:
#             run("chain_freshness", step_freshness)
#         run("websocket_option_ticks", step_websocket, args.seconds)

#     HEADS_FILE.write_text("\n\n".join(heads))
#     REPORT_FILE.write_text(json.dumps(report, indent=2, default=str))
#     print("\n=== Quick read ===")
#     for name, r in report["steps"].items():
#         print(f"{'OK  ' if r.get('ok') else 'FAIL'} {name}", "" if r.get("ok") else f"- {r.get('error')}")
#     chain = report["steps"].get("option_chain", {})
#     ws = report["steps"].get("websocket_option_ticks", {})
#     print("Chain fields:", chain.get("fields_present"))
#     print("WebSocket:", ws.get("msgs_per_sec"), "msgs/s | fields:", ws.get("data_fields"))
#     print(f"\nPaste back: {REPORT_FILE}, {CHAIN_SAMPLE_FILE}"
#           f" (and {HEADS_FILE} if anything failed).")


# if __name__ == "__main__":
#     main()


#!/usr/bin/env python3
"""
Live price monitor for ONE Nifty option contract, over the Indstocks WebSocket.

Default contract: NIFTY 26900 CE, expiry 15 Dec 2026. Change it with arguments:
  python monitor_option.py                                   # the default contract
  python monitor_option.py --strike 25000 --type PE --expiry 2026-12-15
  python monitor_option.py --minutes 30                      # stop by itself after 30 minutes
  python monitor_option.py --mode quote                      # also volume / day high / low

Setup:
  pip install requests websocket-client
  export INDSTOCKS_TOKEN='your token'    # valid until 07:00 IST the next day

What it does:
  1. Looks up the contract's SECURITY_ID in the instruments file (cached for the day).
  2. Shows the last known price from REST straight away.
  3. Streams live ticks, printing each one with its delay (lag) and the change since start.
  4. Pings the server every 20 s to catch a dead connection, ignores heartbeat messages,
     and reconnects with backoff if the stream drops. It stops for good on a token error.
  5. Appends every tick to a CSV, so you can see afterwards how long the stream really ran.
Stop it any time with Ctrl+C.
"""
import argparse
import csv
import io
import json
import os
import re
import sys
import threading
import time
from datetime import date, datetime, timedelta, timezone
from pathlib import Path

import requests
import websocket  # from the websocket-client package

TOKEN = os.environ.get("INDSTOCKS_TOKEN", "")
TOKEN ="REDACTED_TOKEN"

BASE = "https://api.indstocks.com"
WS_URL = "wss://ws-prices.indstocks.com/api/v1/ws/prices"
IST = timezone(timedelta(hours=5, minutes=30))

MONTHS = {m: i for i, m in enumerate(
    ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"], 1)}
EXPIRY_FORMATS = ["%d %b %Y", "%m/%d/%Y %H:%M", "%m/%d/%Y %H:%M:%S", "%m/%d/%Y",
                  "%Y-%m-%d %H:%M:%S", "%Y-%m-%d", "%d-%b-%Y", "%d-%B-%Y"]
OLD_SYMBOL = re.compile(r"^NIFTY(\d{2})([A-Z]{3})(\d{2})(\d+)(CE|PE)$")


# ---------- finding the contract ----------
def parse_expiry(value):
    v = str(value or "").strip()
    for fmt in EXPIRY_FORMATS:
        try:
            return datetime.strptime(v, fmt).date()
        except ValueError:
            continue
    return None


def read_contract(r):
    """One NIFTY option contract from an instruments row, or None."""
    sym = str(r.get("TRADING_SYMBOL", "")).strip().upper()
    if re.split(r"[-\s\d]", sym, maxsplit=1)[0] != "NIFTY":
        return None
    opt = str(r.get("OPTION_TYPE", "")).strip().upper()
    if opt not in ("CE", "PE"):
        m = re.search(r"(CE|PE)$", sym)
        opt = m.group(1) if m else ""
    exp = parse_expiry(r.get("EXPIRY_CODE")) or parse_expiry(r.get("EXPIRY_DATE"))
    try:
        strike = float(r.get("STRIKE_PRICE"))
    except (TypeError, ValueError):
        strike = None
    m = OLD_SYMBOL.match(sym)
    if m:
        yy, mon, dd, k, _ = m.groups()
        exp = exp or date(2000 + int(yy), MONTHS[mon], int(dd))
        strike = strike or float(k)
    if not opt or exp is None or not strike or strike <= 0:
        return None
    return {"id": str(r.get("SECURITY_ID")).strip(), "expiry": exp, "strike": strike,
            "type": opt, "symbol": sym}


def load_contracts():
    cache = Path("indstocks_fno.csv")
    if cache.exists() and date.fromtimestamp(cache.stat().st_mtime) == date.today():
        text = cache.read_text()
    else:
        r = requests.get(BASE + "/market/instruments", params={"source": "fno"},
                         headers={"Authorization": TOKEN}, timeout=60)
        if r.status_code != 200:
            sys.exit(f"Could not download instruments: HTTP {r.status_code} {r.text[:200]}")
        cache.write_text(r.text)
        text = r.text
    rows = csv.DictReader(io.StringIO(text))
    return [c for c in (read_contract(r) for r in rows) if c]


def find_contract(contracts, strike, opt_type, expiry):
    for c in contracts:
        if c["strike"] == strike and c["type"] == opt_type and c["expiry"] == expiry:
            return c
    expiries = sorted({c["expiry"] for c in contracts if c["expiry"] >= date.today()})
    print(f"\nNo NIFTY {strike:g} {opt_type} for {expiry}. Upcoming expiries:")
    print("  " + ", ".join(d.isoformat() for d in expiries[:8]))
    same = sorted({c["strike"] for c in contracts if c["expiry"] == expiry},
                  key=lambda s: abs(s - strike))[:6]
    if same:
        print("Nearest listed strikes for that expiry:", ", ".join(f"{s:g}" for s in sorted(same)))
    sys.exit(1)


# ---------- ticks ----------
def parse_msg(raw):
    """The feed sends JSON inside a JSON string; heartbeats and other frames are ignored."""
    try:
        m = json.loads(raw)
        if isinstance(m, str):
            m = json.loads(m)
        return m if isinstance(m, dict) else None
    except (TypeError, ValueError):
        return None


def market_open_now():
    now = datetime.now(IST)
    return now.weekday() < 5 and (9, 15) <= (now.hour, now.minute) <= (15, 30)


class Monitor:
    def __init__(self, contract, mode, csv_path):
        self.c, self.mode = contract, mode
        self.sid = contract["id"]
        self.stop = threading.Event()
        self.fatal = False
        self.ws = None
        self.first = self.prev = self.high = self.low = None
        self.ticks = self.reconnects = 0
        self.started = time.time()
        self.csv_path = csv_path
        if not Path(csv_path).exists():
            Path(csv_path).write_text("received_at_ist,exchange_time_ist,ltp,lag_ms\n")

    # websocket callbacks
    def on_open(self, ws):
        print(f"[{datetime.now(IST):%H:%M:%S}] connected, subscribing to NFO:{self.sid} ({self.mode})")
        ws.send(json.dumps({"action": "subscribe", "mode": self.mode,
                            "instruments": [f"NFO:{self.sid}"]}))

    def on_message(self, ws, raw):
        msg = parse_msg(raw)
        if not msg or str(msg.get("instrument")) != self.sid:
            return  # heartbeat or another instrument
        data = msg.get("data") or {}
        ltp = data.get("ltp", data.get("close"))
        if ltp is None:
            return
        now_ms = time.time() * 1000
        ts = msg.get("timestamp")
        lag = int(now_ms - ts) if ts else None
        ex_time = datetime.fromtimestamp(ts / 1000, IST) if ts else None
        self.first = self.first if self.first is not None else ltp
        change_prev = 0.0 if self.prev is None else ltp - self.prev
        self.high = ltp if self.high is None else max(self.high, ltp)
        self.low = ltp if self.low is None else min(self.low, ltp)
        self.prev = ltp
        self.ticks += 1
        extra = ""
        if self.mode == "quote":
            extra = f"  vol {data.get('volume')}  hi {data.get('high')}  lo {data.get('low')}"
        print(f"{datetime.now(IST):%H:%M:%S.%f}"[:-3] +
              f"  Rs {ltp:>9.2f}  ({change_prev:+.2f} tick, {ltp - self.first:+.2f} since start)"
              f"  lag {lag if lag is not None else '?'} ms{extra}")
        with open(self.csv_path, "a") as f:
            f.write(f"{datetime.now(IST).isoformat(timespec='milliseconds')},"
                    f"{ex_time.isoformat(timespec='milliseconds') if ex_time else ''},{ltp},{lag}\n")

    def on_error(self, ws, err):
        if isinstance(err, websocket.WebSocketBadStatusException) and err.status_code in (401, 403):
            print("\nToken rejected (401/403). It is valid only until 07:00 IST the next day, and "
                  "generating a newer token elsewhere replaces it. Create a fresh token and rerun.")
            self.fatal = True
            self.stop.set()
        else:
            print(f"[{datetime.now(IST):%H:%M:%S}] connection error: {err}")

    def on_close(self, ws, code, reason):
        print(f"[{datetime.now(IST):%H:%M:%S}] connection closed (code {code}) {reason or ''}")

    # run loop
    def run(self, minutes):
        if minutes:
            threading.Timer(minutes * 60, self.shutdown).start()
        backoff = 1
        while not self.stop.is_set():
            self.ws = websocket.WebSocketApp(
                WS_URL, header=[f"Authorization: {TOKEN}"], on_open=self.on_open,
                on_message=self.on_message, on_error=self.on_error, on_close=self.on_close)
            connected_at = time.time()
            self.ws.run_forever(ping_interval=20, ping_timeout=10)
            if self.stop.is_set():
                break
            if time.time() - connected_at > 60:
                backoff = 1  # it was a healthy connection, start the backoff over
            self.reconnects += 1
            print(f"reconnecting in {backoff}s (reconnect #{self.reconnects})")
            self.stop.wait(backoff)
            backoff = min(backoff * 2, 30)

    def shutdown(self):
        self.stop.set()
        if self.ws:
            try:
                self.ws.close()
            except Exception:  # noqa: BLE001
                pass

    def summary(self):
        mins = (time.time() - self.started) / 60
        print(f"\n--- summary: {self.ticks} ticks in {mins:.1f} min, {self.reconnects} reconnects ---")
        if self.ticks:
            print(f"first {self.first}  last {self.prev}  high {self.high}  low {self.low}")
        print(f"ticks saved to {self.csv_path}")


def rest_snapshot(contract):
    code = f"NFO_{contract['id']}"
    try:
        r = requests.get(BASE + "/market/quotes/ltp", params={"scrip-codes": code},
                         headers={"Authorization": TOKEN}, timeout=15)
        price = (r.json().get("data") or {}).get(code, {}).get("live_price")
        print(f"Last known price (REST): Rs {price}" if price is not None
              else f"No REST price returned: {r.text[:200]}")
    except (requests.RequestException, ValueError) as exc:
        print(f"REST snapshot failed: {exc}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--strike", type=float, default=26900)
    ap.add_argument("--type", dest="opt_type", choices=["CE", "PE"], default="CE")
    ap.add_argument("--expiry", default="2026-12-15", help="YYYY-MM-DD")
    ap.add_argument("--mode", choices=["ltp", "quote"], default="ltp")
    ap.add_argument("--minutes", type=float, default=0, help="stop after N minutes (0 = until Ctrl+C)")
    args = ap.parse_args()
    if not TOKEN:
        sys.exit("Set INDSTOCKS_TOKEN first (see the top of this file).")

    expiry = datetime.strptime(args.expiry, "%Y-%m-%d").date()
    contract = find_contract(load_contracts(), args.strike, args.opt_type, expiry)
    print(f"Contract: {contract['symbol']}  (SECURITY_ID {contract['id']})")
    if not market_open_now():
        print("Note: the market looks closed (NSE trades Mon-Fri 9:15-15:30 IST), so expect no live ticks.")
    rest_snapshot(contract)

    csv_path = f"ticks_NIFTY_{args.strike:g}_{args.opt_type}_{expiry}.csv"
    mon = Monitor(contract, args.mode, csv_path)
    try:
        mon.run(args.minutes)
    except KeyboardInterrupt:
        mon.shutdown()
    mon.summary()
    sys.exit(2 if mon.fatal else 0)


if __name__ == "__main__":
    main()