"""A stand-in for every site the recorders read, at about the real size, to try the jobs where the sites cannot be reached.

    python3 standin_server.py 9900 &
    export RECORDER_HOST_MAP=$(python3 standin_server.py --map 9900)
    optionselling-rs record quotes --db /tmp/try/desk.db --now

Prices are made up. The answers have the layout of the real ones: read from INDstocks' documentation and from the
exchanges' own files on 22 Dec 2026. `--refuse nse` answers 403 to everything of NSE, as it does to some cloud servers.
"""
import datetime as dt
import io
import json
import math
import os
import random
import sys
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

HOSTS = {
    "api.indstocks.com": "ind", "nsearchives.nseindia.com": "nsa", "www.nseindia.com": "nse", "www.nseindia.in": "nse2",
    "www.bseindia.com": "bse", "api.bseindia.com": "bseapi", "query1.finance.yahoo.com": "y1", "query2.finance.yahoo.com": "y2",
    "stooq.com": "stooq",
}
STOCKS = 210
STRIKES = 25  # each side
LOTS = [75, 125, 250, 500, 700, 1100, 2500]
INDICES = {"NIFTY": (26000, 50, 65, 40000001, "NSE"), "BANKNIFTY": (59000, 100, 30, 40000003, "NSE"),
           "FINNIFTY": (27500, 50, 60, 40000100, "NSE"), "MIDCPNIFTY": (13800, 25, 120, 40000093, "NSE"),
           "NIFTYNXT50": (69000, 100, 25, 40000040, "NSE"), "SENSEX": (85000, 100, 20, 40000006, "BSE")}


def today():
    return (dt.datetime.now(dt.timezone.utc) + dt.timedelta(hours=5.5)).date()


def last_tuesday(y, m):
    d = dt.date(y + m // 12, m % 12 + 1, 1) - dt.timedelta(days=1)
    return d - dt.timedelta(days=(d.weekday() - 1) % 7)


def monthlies(n):
    t, out, k = today(), [], 0
    while len(out) < n:
        m = t.month - 1 + k
        e = last_tuesday(t.year + m // 12, m % 12 + 1)
        if e >= t:
            out.append(e)
        k += 1
    return out


NAMES = ["RELIANCE", "M&M", "BAJAJ-AUTO", "360ONE", "HDFCBANK", "NAM-INDIA"] + [f"STK{chr(65 + i // 26)}{chr(65 + i % 26)}" for i in range(STOCKS - 6)]
R = random.Random(7)
SPOT = {n: round(math.exp(R.uniform(4.6, 9.2)), 2) for n in NAMES}
VOL = {n: R.uniform(0.18, 0.5) for n in NAMES}


def step(x):
    raw = x * 0.01
    base = 10 ** math.floor(math.log10(raw))
    return next(b * base for b in (1, 2.5, 5, 10) if b * base >= raw)


def ncdf(x):
    return 0.5 * (1 + math.erf(x / math.sqrt(2)))


def bs(s, k, days, vol, call, r=0.065):
    t = max(days, 0.3) / 365
    f, sd = s * math.exp(r * t), vol * math.sqrt(t)
    d1 = math.log(f / k) / sd + sd / 2
    c = math.exp(-r * t) * (f * ncdf(d1) - k * ncdf(d1 - sd))
    return max(c if call else c - math.exp(-r * t) * (f - k), 0.05)


CONTRACT, FNO, EQ = {}, [], []
# the other liquid NSE stocks (the live movers list) and as many that are hardly traded, by their place from 300000 on
with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../../../python/optionselling/trained/stocks/liquid.csv")) as f:
    MORE = [x.split(",")[0] for x in f.read().split()[1:] if x.split(",")[0] not in NAMES]
MORE += [f"SMALL{i}" for i in range(900)]


def build():
    head = "EXCH,SEGMENT,SECURITY_ID,INSTRUMENT_NAME,EXPIRY_CODE,TRADING_SYMBOL,LOT_UNITS,CUSTOM_SYMBOL,EXPIRY_DATE,STRIKE_PRICE,OPTION_TYPE,TICK_SIZE,EXPIRY_FLAG,SM_EXPIRY_CODE,SEM_SERIES,SYMBOL_NAME,ISIN"
    FNO.append(head)
    EQ.append(head)
    sid = 50000
    for i, n in enumerate(NAMES):
        isin = f"INE{i:05d}A01"
        EQ.append(f"NSE,E,{1000 + i},EQUITY,0,{n}-EQ,1,{n},,,,0.05,,0,EQ,{n},{isin}")
        EQ.append(f"BSE,E,{500000 + i},EQUITY,0,{n},1,{n},,,,0.05,,0,A,{n},{isin}")
        s, st = SPOT[n], step(SPOT[n])
        mid = round(s / st) * st
        for e in monthlies(3):
            for k in range(-STRIKES, STRIKES + 1):
                strike = round(mid + k * st, 2)
                if strike <= 0:
                    continue
                for kind in ("CE", "PE"):
                    sid += 1
                    tag = e.strftime("%b%Y")
                    FNO.append(f"NSE,D,{sid},OPTSTK,{e},{n}-{tag}-{strike:g}-{kind},{LOTS[i % 7]},{n} {e:%d %b} {strike:g} {kind},{e:%Y-%m-%d} 14:30:00,{strike:.5f},{kind},5,M,0,XX,{n},")
                    CONTRACT[f"NFO_{sid}"] = (n, e, strike, kind == "CE")
    for i, n in enumerate(MORE):
        EQ.append(f"NSE,E,{300000 + i},EQUITY,0,{n}-EQ,1,{n},,,,0.05,,0,EQ,{n},INE{50000 + i}A01")
    for n, (s, st, lot, _, ex) in INDICES.items():
        for e in monthlies(3) + [today() + dt.timedelta(days=d) for d in (3, 10)]:
            for k in range(-60, 61):
                for kind in ("CE", "PE"):
                    sid += 1
                    strike = round(s / st) * st + k * st
                    FNO.append(f"{ex},D,{sid},OPTIDX,{e},{n}-{e:%d%b%Y}-{strike:g}-{kind},{lot},{n} {e:%d %b} {strike:g} {kind},{e:%Y-%m-%d} 14:30:00,{strike:.5f},{kind},5,W,0,XX,{n},")
    for i in range(8000):  # everything else that is listed
        EQ.append(f"{'NSE' if i % 3 else 'BSE'},E,{100000 + i},EQUITY,0,OTHER{i}{'-EQ' if i % 3 else ''},1,OTHER{i},,,,0.05,,0,EQ,OTHER{i},INF{i:06d}01")


def mover(i):
    """A stock's day so far: most stay within 2%, one in fifteen climbs, and some of those fall back."""
    r = random.Random(i)
    t = dt.datetime.now(dt.timezone.utc) + dt.timedelta(hours=5.5)
    done = min(1.0, max(0.02, (t.hour * 60 + t.minute - 555) / 375)) if t.weekday() < 5 and t.hour >= 9 else 1.0
    prev, climbs = round(math.exp(r.uniform(3.2, 8.2)), 2), r.random() < 0.067
    best, peak, fades = (r.uniform(4, 19) if climbs else r.gauss(0, 1.2)), r.uniform(0.05, 0.9), r.random() < 0.35
    at = lambda x: best * min(1, x / peak) * (1 - (0.7 * (x - peak) / (1 - peak) if fades and x > peak else 0))
    last, high = prev * (1 + at(done) / 100), prev * (1 + max(at(done), at(min(done, peak)), 0.3) / 100)
    lv = lambda p: {"quantity": 100, "price": round(p, 2)}
    return {"live_price": round(last, 2), "day_open": round(prev * 1.003, 2), "day_high": round(high, 2), "day_low": round(prev * 0.99, 2), "prev_close": prev, "volume": int(6e8 * r.uniform(0.3, 3) * done / prev),
            "upper_circuit": round(prev * 1.2, 2), "lower_circuit": round(prev * 0.8, 2), "market_depth": {str(300000 + i): {"depth": [{"buy": lv(last * 0.999), "sell": lv(last * 1.001)} for _ in range(5)]}}}


def quote(code):
    if code.startswith("NSE_") and int(code[4:]) >= 300000:
        return mover(int(code[4:]) - 300000)
    if code.startswith("NSE_"):
        n = NAMES[int(code[4:]) - 1000]
        s = SPOT[n]
        return {"live_price": s, "day_change": 1.2, "day_open": s * 0.995, "day_high": s * 1.012, "day_low": s * 0.99, "prev_close": s * 0.998,
                "52week_high": s * 1.4, "52week_low": s * 0.7, "upper_circuit": s * 1.2, "lower_circuit": s * 0.8, "volume": 1234567}
    n, e, k, call = CONTRACT[code]
    p = bs(SPOT[n], k, (e - today()).days, VOL[n], call)
    wide = 0.01 + 0.04 * abs(k / SPOT[n] - 1) * 10
    lot = LOTS[NAMES.index(n) % 7]
    lv = lambda j, side: {"quantity": lot * (j + 1), "price": round(p * (1 + side * wide * (1 + j) / 2), 2)}
    return {"live_price": round(p, 2), "day_open": p, "day_high": p * 1.2, "day_low": p * 0.8, "prev_close": p, "volume": 120 * lot,
            "market_depth": {code[4:]: {"aggregate": {"total_buy": 9999.0, "total_sell": 8888.0}, "depth": [{"buy": lv(j, -1), "sell": lv(j, 1)} for j in range(5)]}},
            "open_interest": 3000 * lot, "open_interest_change": 1.5}


def chain(q):
    sid, e = q["underlying-scrip"][0], dt.date.fromisoformat(q["expiry"][0])
    if q["segment"][0] == "INDEX":
        s, st = next((v[0], v[1]) for v in INDICES.values() if str(v[3]) == sid)
        vol = 0.13
    else:
        n = NAMES[int(sid) - 1000]
        s, st, vol = SPOT[n], step(SPOT[n]), VOL[n]
    out = {}
    for k in range(-STRIKES, STRIKES + 1):
        x = round(round(s / st) * st + k * st, 2)
        if x <= 0:
            continue
        leg = {}
        for side in ("ce", "pe"):
            p = bs(s, x, (e - today()).days, vol * (1 + (0.3 if x < s else 0.1) * abs(x / s - 1)), side == "ce")
            oi = int(50000 * math.exp(-abs(k) / 8))
            leg[side] = {"last_price": round(p, 2), "previous_close_price": round(p * 0.98, 2), "oi": oi, "previous_oi": oi - 1200, "volume": 900,
                         "previous_volume": 800, "top_bid_price": round(p * 0.99, 2), "top_ask_price": round(p * 1.01, 2), "iv": vol * 100, "delta": 0.5}
        out[f"{x:.6f}"] = leg
    return {"status": "success", "data": {"underlying_ltp": s, "strikes": out}}


UDIFF = ("TradDt,BizDt,Sgmt,Src,FinInstrmTp,FinInstrmId,ISIN,TckrSymb,SctySrs,XpryDt,FininstrmActlXpryDt,StrkPric,OptnTp,FinInstrmNm,OpnPric,HghPric,LwPric,"
         "ClsPric,LastPric,PrvsClsgPric,UndrlygPric,SttlmPric,OpnIntrst,ChngInOpnIntrst,TtlTradgVol,TtlTrfVal,TtlNbOfTxsExctd,SsnId,NewBrdLotQty,Rmks,Rsvd1,Rsvd2,Rsvd3,Rsvd4")


def bhavcopy(day, bse=False):
    rnd = random.Random(day.toordinal())
    out = [UDIFF]
    ex = [e for e in monthlies(3)]
    while (ex[0] - day).days > 31:  # a past day had its own expiries
        first = ex[0].replace(day=1) - dt.timedelta(days=1)
        ex.insert(0, last_tuesday(first.year, first.month))
    todo = [("SENSEX", *INDICES["SENSEX"][:2], 0.13, "IDO")] if bse else (
        [(n, v[0], v[1], 0.13, "IDO") for n, v in INDICES.items() if v[4] == "NSE"] + [(n, SPOT[n], step(SPOT[n]), VOL[n], "STO") for n in NAMES])
    for n, s, st, vol, kind in todo:
        vol *= rnd.uniform(0.8, 1.2)
        for e in ex[:3]:
            out.append(f"{day},{day},FO,NSE,{kind[:2]}F,1,,{n},,{e},{e},,,{n}FUT,{s},{s},{s},{s * 1.002:.2f},{s},{s},{s},{s},500000,{rnd.randint(-9000, 9000)},4000,1,1,F1,100,,,,,")
            for k in range(-STRIKES, STRIKES + 1):
                x = round(round(s / st) * st + k * st, 2)
                if x <= 0:
                    continue
                for c in ("CE", "PE"):
                    p = bs(s, x, (e - day).days, vol * (1 + (0.4 if x < s else 0.1) * abs(x / s - 1) * 5), c == "CE")
                    oi = int(50000 * math.exp(-abs(k) / 8))
                    out.append(f"{day},{day},FO,NSE,{kind},1,,{n},,{e},{e},{x:.2f},{c},{n}{x:g}{c},{p:.2f},{p:.2f},{p:.2f},{p:.2f},{p:.2f},{p:.2f},{s},{p:.2f},{oi},{rnd.randint(-900, 900)},{int(300 * math.exp(-abs(k) / 6)) + 1},1,1,F1,100,,,,,")
    return "\n".join(out) + "\n"


PART = """"Participant wise Open Interest (no. of contracts) in Equity Derivatives as on {:%b %d, %Y}",,,,,,,,,,,,,,
Client Type,Future Index Long,Future Index Short,Future Stock Long,Future Stock Short       ,Option Index Call Long,Option Index Put Long,Option Index Call Short,Option Index Put Short,Option Stock Call Long,Option Stock Put Long,Option Stock Call Short,Option Stock Put Short,Total Long Contracts      ,Total Short Contracts
Client,223344,123344,2576742,351402,2774429,2097979,2982538,1719084,1330725,416801,1446804,828820,6267420,5149111
DII,54372,27224,344641,4302204,2661,107306,1600,1200,2741,40248,442624,32571,551969,4807423
FII,70744,120463,3576742,2551402,774429,1097979,982538,719084,330725,416801,446804,328820,6267420,5149111
Pro,60000,137429,500000,420000,900000,800000,850000,760000,300000,250000,280000,240000,2810000,2687429
TOTAL,408460,408460,6998125,7625008,4451519,4103264,4816676,3199368,1964191,1124101,2616232,1430211,18799660,18079955
"""


def zipped(name, text):
    b = io.BytesIO()
    with zipfile.ZipFile(b, "w", zipfile.ZIP_DEFLATED) as z:
        for n, t in (name if isinstance(name, list) else [(name, text)]):
            z.writestr(n, t)
    return b.getvalue()


class H(BaseHTTPRequestHandler):
    refuse, calls = set(), {}
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def send(self, status, body, kind="application/json", extra=()):
        if isinstance(body, (dict, list)):
            body = json.dumps(body)
        if isinstance(body, str):
            body = body.encode()
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        for k, v in extra:
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        u = urlsplit(self.path)
        site, _, path = u.path.lstrip("/").partition("/")
        q = parse_qs(u.query)
        if site == "calls":
            return self.send(200, H.calls)
        H.calls[site] = H.calls.get(site, 0) + 1
        if site in H.refuse:
            return self.send(403, "<html>Access Denied</html>", "text/html")
        d = today()
        if site == "ind":
            if self.headers.get("Authorization") != "standin-token":
                return self.send(401, {"status": "failure"})
            if path == "market/instruments":
                return self.send(200, "\n".join(FNO if q["source"][0] == "fno" else EQ) + "\n", "text/csv")
            if path.startswith("market/quotes/"):
                codes = q["scrip-codes"][0].split(",")
                if len(codes) > 1000:
                    return self.send(400, {"status": "failure"})
                got = {c: quote(c) for c in codes}
                if path.endswith("ltp"):
                    got = {c: {"live_price": v["live_price"]} for c, v in got.items()}
                return self.send(200, {"status": "success", "data": got})
            if path == "market/option-chain":
                return self.send(200, chain(q))
        if site == "nsa":
            name = path.rsplit("/", 1)[-1]
            if name == "fo_secban.csv":
                return self.send(200, f"Securities in Ban For Trade Date {d:%d-%b-%Y}:\n".upper().replace("SECURITIES IN BAN FOR TRADE DATE", "Securities in Ban For Trade Date") + "1,STKAA\n2,STKAB\n", "text/csv")
            if name.startswith("BhavCopy_NSE_FO"):
                day = dt.datetime.strptime(name.split("_")[6], "%Y%m%d").date()
                if day.weekday() > 4:
                    return self.send(404, "none")
                return self.send(200, zipped(name[:-4], bhavcopy(day)), "application/zip")
            if name.startswith("fao_participant_oi_"):
                return self.send(200, PART.format(dt.datetime.strptime(name[19:27], "%d%m%Y")), "text/csv")
            if name.startswith("PR"):
                bm = "Company Name|Symbol|Board Meeting Date|Purpose\n" + "".join(f"{n} Limited|{n}|{d + dt.timedelta(days=9):%d-%b-%Y}|Financial Results\n" for n in NAMES[20:40])
                return self.send(200, zipped([("Pd221226.csv", "x\n"), ("Bm221226.txt", bm)], None), "application/zip")
        if site in ("nse", "nse2"):
            if path == "":
                return self.send(200, "<html></html>", "text/html", [("Set-Cookie", "nsit=abc; path=/"), ("Set-Cookie", "bm_sv=def; path=/")])
            if "nsit=abc" not in (self.headers.get("Cookie") or ""):
                return self.send(401, "no cookies")
            if path == "api/marketStatus":
                return self.send(200, {"marketState": [], "giftnifty": {"INSTRUMENTTYPE": "FUTIDX", "SYMBOL": "NIFTY", "EXPIRYDATE": "29-Dec-2026", "OPTIONTYPE": "-", "STRIKEPRICE": "-",
                                                                          "LASTPRICE": 26111.5, "DAYCHANGE": "85.50", "PERCHANGE": " 0.33", "CONTRACTSTRADED": 71000, "TIMESTMP": f"{d:%d-%b-%Y} 08:45", "id": "x"}})
            if path == "api/event-calendar":
                return self.send(200, [{"symbol": n, "company": n, "purpose": "Financial Results/Dividend", "bm_desc": "to consider", "date": f"{d + dt.timedelta(days=5):%d-%b-%Y}"} for n in NAMES[:12]]
                                 + [{"symbol": "STKAC", "company": "x", "purpose": "Fund Raising", "bm_desc": "", "date": f"{d + dt.timedelta(days=2):%d-%b-%Y}"}])
        if site == "bse" and "BhavCopy_BSE_FO" in path:
            return self.send(200, bhavcopy(dt.datetime.strptime(path.split("_")[6], "%Y%m%d").date(), True), "text/csv")
        if site == "bseapi":
            return self.send(200, [{"scrip_Code": str(500000 + i), "short_name": NAMES[i], "Long_Name": "x", "meeting_date": f"{d + dt.timedelta(days=5):%d %b %Y}", "URL": "x"} for i in range(8)])
        if site in ("y1", "y2"):
            now = int(dt.datetime.now().timestamp())
            ts = [now - 86400 * k for k in (4, 3, 2, 1)] + [now - 60]
            return self.send(200, {"chart": {"result": [{"meta": {"regularMarketPrice": 101.0, "regularMarketTime": now - 60, "gmtoffset": 0}, "timestamp": ts,
                                                         "indicators": {"quote": [{"close": [97, 98, 99, 100, 101]}]}}], "error": None}})
        self.send(404, "none")


if __name__ == "__main__":
    a = sys.argv[1:]
    if a[0] == "--map":
        print(",".join(f"{h}=http://127.0.0.1:{a[1]}/{s}" for h, s in HOSTS.items()))
        sys.exit()
    if "--refuse" in a:
        H.refuse = {s for s in HOSTS.values() if s.startswith(a[a.index("--refuse") + 1][:3])}
    build()
    print(f"{len(FNO)} F&O and {len(EQ)} equity instruments", flush=True)
    ThreadingHTTPServer(("127.0.0.1", int(a[0])), H).serve_forever()
