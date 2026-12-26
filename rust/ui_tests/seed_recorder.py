"""Sample recorder and prediction files for a test desk: python3 seed_recorder.py DESK_FOLDER

Writes what the recorder jobs write (recorder.db, predictions.db) with made-up numbers, so the pages read them through
the desk's own routes. The tables' definitions are read out of the crate, so a change there shows up here."""
import json, math, os, random, re, sqlite3, sys
from datetime import datetime, timedelta, timezone

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "crates", "recorder", "src")
random.seed(7)
out = os.path.join(sys.argv[1], "recorder")
os.makedirs(out, exist_ok=True)


def make(name, source):
    p = os.path.join(out, name)
    for x in (p, p + "-wal", p + "-shm"):
        if os.path.exists(x):
            os.remove(x)
    c = sqlite3.connect(p)
    c.executescript(re.search(r'SCHEMA: &str = "(.*?)\n";', open(os.path.join(ROOT, source)).read(), re.S).group(1))
    return c


def put(c, table, **kw):
    c.execute(f"INSERT INTO {table} ({','.join(kw)}) VALUES ({','.join('?' * len(kw))})", list(kw.values()))


now = datetime.now(timezone.utc).replace(tzinfo=None) + timedelta(minutes=330)
days = []
d = now.date()
if now.hour < 16:
    d -= timedelta(days=1)
while len(days) < 14:
    if d.weekday() < 5:
        days.append(d.isoformat())
    d -= timedelta(days=1)
today = now.date().isoformat()
at = lambda day, t="16:25:00": f"{day}T{t}+05:30"

STOCKS = [("BSE", "Exchanges", 2814), ("PERSISTENT", "IT", 6420), ("DIXON", "Electronics", 14980), ("MCX", "Exchanges", 10240), ("COFORGE", "IT", 1905),
          ("HAL", "Defence", 4872), ("KALYANKJIL", "Jewellery", 548), ("BEL", "Defence", 412), ("TRENT", "Retail", 5310), ("PAYTM", "Fintech", 1322), ("CDSL", "Exchanges", 1688),
          ("INDIGO", "Airlines", 5745), ("LTIM", "IT", 6010), ("MAZDOCK", "Defence", 2790), ("RBLBANK", "Banks", 298), ("TATACHEM", "Chemicals", 798), ("NATIONALUM", "Metals", 268),
          ("IDEA", "Telecom", 9.42), ("BANDHANBNK", "Banks", 152), ("SAIL", "Metals", 131), ("PNB", "Banks", 118), ("NMDC", "Metals", 76.4), ("DLF", "Realty", 742),
          ("RELIANCE", "Oil and gas", 1498), ("INFY", "IT", 1604), ("HDFCBANK", "Banks", 1986), ("ITC", "Consumer goods", 402), ("SBIN", "Banks", 902)]
UP, DOWN = STOCKS[:14], STOCKS[14:23]

p = make("predictions.db", "predlog.rs")


def forecast(day, scored):
    for lst, target, sign in ((UP, "close_up_chance", 1), (DOWN, "close_down_chance", -1)):
        order = lst[:]
        if scored:
            random.shuffle(order)
        for i, (sym, sector, px) in enumerate(order):
            chance = round(0.31 * math.exp(-0.05 * i) + random.uniform(-0.004, 0.004), 4)
            nd = random.uniform(1.6, 3.2)
            move = round(sign * nd * random.uniform(2.0, 2.9), 2)
            broke = i % 3 == 0
            level = round(px * (1 - sign * 0.008 if broke else 1 + sign * random.uniform(0.004, 0.02)), 2)
            real = round(sign * abs(random.gauss(nd * 1.7, nd * 1.5)), 2)
            hit = abs(real) >= 3 * nd * 0.8
            extra = {"rank": i + 1, "sector": sector, "close": px, "atr": round(px * nd / 100, 2), "breakout": level, "broken": broke,
                     "volume_x": round(random.uniform(0.9, 3.4), 2), "move_pct": move, "against": round(random.uniform(0.06, 0.16), 4)}
            base = dict(day=day, made_at=at(day), model="stock_forecaster", version="v1", instrument=sym, ref=f"{day} +5", horizon="5 trading days", sessions=5)
            done = dict(status="scored", scored_at=at(today, "16:26:00")) if scored else {}
            put(p, "predictions", target=target, kind="chance", value=chance, baseline=0.12, level=round(sign * 3 * nd, 2), extra=json.dumps(extra), **base,
                **(dict(done, actual=float(hit), error=round(hit - chance, 4), baseline_error=round(hit - 0.12, 4)) if scored else {}))
            other = "up5_pct" if sign > 0 else "dn5_pct"
            put(p, "predictions", target=other, kind="number", value=move, unit="%", **base, **(dict(done, actual=real, error=round(real - move, 2)) if scored else {}))


for k, day in enumerate(reversed(days[:12])):
    forecast(day, k < 7)
    for model, picks in (("picker_rule", ["BSE", "MCX", "TRENT", "RBLBANK", "IDEA", "HAL", "DIXON", "SAIL", "BEL", "PNB"]),
                         ("picker_learned", ["PERSISTENT", "BSE", "TATACHEM", "DIXON", "KALYANKJIL", "RBLBANK", "PAYTM", "COFORGE", "NATIONALUM", "CDSL"])):
        for i, sym in enumerate(picks):
            px = next(x[2] for x in STOCKS if x[0] == sym)
            side = -1 if any(sym == x[0] for x in DOWN) else 1
            r = round(random.gauss(0.04 if model == "picker_learned" else -0.05, 1.1), 3)
            put(p, "predictions", day=day, made_at=at(day), model=model, version="v1", instrument=sym, ref=f"{day} +5", target="pick_r", horizon="5 trading days", sessions=5,
                kind="class", label="top 5" if i < 5 else "6 to 10", confidence=0.5, unit="R", extra=json.dumps({"rank": i + 1, "side": side, "score": 0.4, "close": px, "atr": round(px * 0.024, 2)}),
                **(dict(status="scored", actual=r, scored_at=at(today)) if k < 7 else {}))
p.commit()

r = make("recorder.db", "db.rs")
for name, v, ch in (("gift_nifty", 25812, 0.18), ("spx", 6842.1, 0.42), ("ndx", 25410.6, 0.61), ("dow", 47960, 0.12), ("us_vix", 14.9, -3.2), ("brent", 63.4, -0.55), ("usdinr", 90.12, 0.08), ("nikkei", 50120, 0.35), ("hangseng", 26010, -0.21)):
    put(r, "cues", day=today, at=at(today, "08:45:00"), name=name, value=v, change_pct=ch, as_of=at(today, "08:44:00"), source="nse" if name == "gift_nifty" else "yahoo")
put(r, "cues", day=days[0] if days[0] != today else days[1], at=at(days[0] if days[0] != today else days[1], "15:35:00"), name="gift_nifty", value=25768, change_pct=0.1, as_of=None, source="nse")
IX = [("NIFTY", 26142, 1.18, 26500, 26000, 11.2), ("BANKNIFTY", 59418, 0.92, 60000, 59000, 13.4), ("SENSEX", 85604, 1.05, 86000, 85000, 11.0), ("FINNIFTY", 27810, 0.88, 28000, 27500, 12.9)]
for n, day in enumerate(reversed(days)):
    for sym, spot, pcr, cw, pw, iv in IX:
        put(r, "flow_days", day=day, symbol=sym, source="nse", spot=spot, call_oi=1.62e8, put_oi=1.62e8 * pcr, call_oi_chg=4.1e6, put_oi_chg=6.3e6, call_vol=9e8, put_vol=8e8, pcr_oi=pcr, pcr_vol=0.9,
            iv_expiry="2026-12-29", atm_iv=round(iv + math.sin(n) * 1.3, 2), put_iv25=iv + 1.4, call_iv25=iv - 0.3, skew=1.7, call_wall=cw, put_wall=pw, fut_oi=1.7e7, fut_oi_chg=-2.1e5, made_at=at(day, "19:45:00"))
    for who, l, s in (("FII", 61000 + 900 * n, 154000 - 700 * n), ("DII", 82000, 41000), ("Client", 240000, 190000), ("Pro", 52000, 60000)):
        put(r, "participant_oi", day=day, who=who, fut_index_long=l, fut_index_short=s, fut_stock_long=1e6, fut_stock_short=9e5, call_index_long=4e5, put_index_long=6e5, call_index_short=5e5, put_index_short=4e5,
            call_stock_long=1e5, put_stock_long=8e4, call_stock_short=1.4e5, put_stock_short=9e4)
for day in days[:5]:
    for i, (sym, _, px) in enumerate(STOCKS):
        if sym in ("IDEA", "NMDC"):
            continue
        sp = round(0.7 + 0.17 * i + random.uniform(-0.1, 0.1), 2)
        put(r, "quote_days", day=day, symbol=sym, expiry="2026-12-29", **{k: v for k, v in dict(quoted_pct=94, atm_spread_pct=sp, atm_spread_rs=round(px * 0.03 * sp / 100, 2), otm_spread_pct=sp * 1.8, p90_spread_pct=sp * 2.4, open_spread_pct=sp * 1.9, lot=500,
            cost_per_lot=round(px * 0.03 * sp / 100 * 500, 0), bid_lots=3, ask_lots=3, volume=4e6, oi=9e6).items() if k in {c[1] for c in r.execute("PRAGMA table_info(quote_days)")}})
for day in {today, days[0]} | {(now.date() + timedelta(days=k)).isoformat() for k in range(1, 5)}:
    put(r, "ban_days", day=day, stocks=1, fetched_at=at(today, "08:10:00"), source="nse")
    put(r, "ban_list", day=day, symbol="KALYANKJIL")
for sym, k in (("COFORGE", 2), ("LTIM", 6), ("HAL", 9)):
    put(r, "results_dates", symbol=sym, day=(now.date() + timedelta(days=k)).isoformat(), source="bse", purpose="Results", first_seen=today, last_seen=today)
for job in ("quotes", "flow", "cues", "calendar", "predictions", "stocks", "benchmarks"):
    put(r, "job_runs", job=job, started_at=at(today, "08:45:00"), ended_at=at(today, "08:45:09"), status="ok", detail="sample", calls=12, bytes=100000, peak_mb=30, cpu_s=0.4)
r.commit()

# the stock algo's books: two open trades and a few closed ones in each, the same shape the job writes
b = make("stock_algo.db", "stock_algo/book.rs")
ist = lambda day, h, m: int(datetime.fromisoformat(f"{day}T{h:02}:{m:02}:00+05:30").timestamp())
last = (now.date() + timedelta(days=6)).isoformat()
LEGS = {"buy": [(1, 0, "CE")], "sell": [(-1, 0, "PE")], "debit_spread": [(1, 0, "CE"), (-1, 2, "CE")], "iron_condor": [(1, -4, "PE"), (-1, -2, "PE"), (-1, 2, "CE"), (1, 4, "CE")]}
NAMES = {"buy": "bought option", "sell": "sold option", "debit_spread": "debit spread", "iron_condor": "iron condor"}


def paper(sim, style, inst, sym, px, day, t, out=None, reason=None, net=None, says=None, manager=None, twin=None, mark=0, lot=500, risk=4200):
    step = max(1, round(px * 0.01 / 5) * 5)
    k0 = round(px / step) * step
    prem = lambda n: max(1.0, px * 0.022 - abs(n) * step * 0.3)
    legs = [{"q": q, "x": k0 + n * step, "k": k, "e": "2026-12-29", "code": "NFO_1", "in": round(prem(n), 2), "now": round(prem(n) * (1.12 if q > 0 else 0.93), 2), "out": round(prem(n) * 1.1, 2) if out else None} for q, n, k in LEGS[inst]]
    pnl = style in ("multiday", "neutral")
    side = 1
    body = dict(style=style, inst=inst, code="NSE_1", side=side, lots=1, lot=lot, legs=legs, entry_day=day, slot=0.2, spot_in=px, spot=round(px * 1.006, 2), atr=px * 0.024, nd=0.017, vix_in=13.1,
                stop=None if pnl or style == "btst_am" else round(px * 0.989, 2), target=None if pnl or style == "btst_am" else round(px * 1.03, 2), pnl_stop=-risk if pnl else None, pnl_target=2 * risk if pnl else None,
                risk=risk, margin=round(px * lot * (0.21 if inst == "sell" else 0.03)), pred=0.24, target_r=2.0, risk_pct=1.2, signal="through its 20-day high, up more than an average day", expiry="2026-12-29", last_day=last if pnl else today,
                mark=mark if net is None else net, best=max(mark, 0), worst=min(mark, 0), looked=None, says=says, reason=reason, gross=None if net is None else net + 180, costs=None if net is None else 180, r=None if net is None else round(net / risk, 2), manager=manager)
    put(b, "trades", sim=sim, symbol=sym, status="closed" if out else "open", entry_ts=ist(day, *t), exit_ts=out, net=net, twin=twin, body=json.dumps(body))
    return b.execute("SELECT last_insert_rowid()").fetchone()[0]


d0, d1, d2 = days[0], days[1], days[2]
for sim, style, insts in (("s5_intraday", "intraday", ("buy", "debit_spread")), ("s5_btst", "btst", ("debit_spread", "buy")), ("s5_btst2", "btst_am", ("buy", "sell")), ("s5_multiday", "multiday", ("debit_spread", "buy")), ("s5_sell", "multiday", ("sell", "sell")), ("s5_buy", "multiday", ("buy", "buy"))):
    for i, (sym, _, px) in enumerate(random.sample(UP, 5)):
        if i < 2:
            paper(sim, style, insts[i], sym, px, today if style == "intraday" else d1, (11, 5), mark=round(random.uniform(-1800, 3900)))
        else:
            net = round(random.uniform(-4200, 6400))
            day = [d0, d1, d2][i - 2]
            paper(sim, style, insts[i % 2], sym, px, day, (10, 35), out=ist(day, 14, 20), reason="target" if net > 3000 else "stop" if net < -3000 else "time", net=net)
    put(b, "decisions", ts=ist(today, 10, 15), sim=sim, piece=style, text="14 signals looked at, no trade: the best, SAIL bought option (up), is expected to make +0.06R and the bar is 0.10R.")
for sym, px, inst, mark, says in (("PERSISTENT", 6420, "debit_spread", 2610, "Kept at the 15:20 look: it stood at +0.41R and was expected to make +0.18R from here."), ("HAL", 4872, "buy", -940, None)):
    i = paper("s6", "multiday", inst, sym, px, d1, (11, 25), mark=mark, says=says)
    paper("s6~plain", "multiday", inst, sym, px, d1, (11, 25), mark=mark, twin=i)
paper("s6", "neutral", "iron_condor", "ITC", 402, d1, (15, 20), mark=520, lot=1600)
i = paper("s6", "multiday", "buy", "TRENT", 5310, d2, (10, 45), out=ist(d0, 15, 20), reason="manager", net=-1380, manager=[{"ts": ist(d0, 15, 20), "act": "exit", "text": "Closed at the 15:20 look: it stood at -0.33R and was expected to make -0.21R from here."}])
paper("s6~plain", "multiday", "buy", "TRENT", 5310, d2, (10, 45), out=ist(d0, 15, 26), reason="stop", net=-4350, twin=i)
paper("s6", "btst_am", "debit_spread", "MCX", 10240, d1, (15, 20), out=ist(d0, 9, 20), reason="morning", net=3120)
for t, x in ((15, "Opened ITC iron condor: expected +0.27R, risk Rs 4200, margin Rs 19296. It is up more than an average day."), (11, "BEL bought option (up) was worth +0.13R but 3 multi-day trades are open already.")):
    put(b, "decisions", ts=ist(today, t, 20), sim="s6", piece="multiday", text=x)
put(b, "state", key="status", value=json.dumps({"state": "running", "message": "", "ts": ist(today, 11, 25), "models": "2026-12-18"}))
put(b, "state", key="scan", value=json.dumps({"ts": ist(today, 11, 25), "stocks": 204, "signals": 6, "decided": 6, "opened": 1}))
b.commit()
# the live movers: a finished day's list, and the days before it
m = make("movers.db", "movers.rs")
OTHERS = [("KIRLOSENG", "Kirloskar Oil Engines Ltd", 1384), ("GRSE", "Garden Reach Shipbuilders", 2610), ("HBLENGINE", "HBL Engineering Ltd", 842), ("WOCKPHARMA", "Wockhardt Ltd", 1466), ("RATEGAIN", "RateGain Travel Tech", 705), ("SHAKTIPUMP", "Shakti Pumps (India) Ltd", 812),
          ("JWL", "Jupiter Wagons Ltd", 371), ("TARIL", "Transformers and Rectifiers", 318), ("ZENTEC", "Zen Technologies Ltd", 1522), ("NETWEB", "Netweb Technologies India", 3340), ("TEJASNET", "Tejas Networks Ltd", 548), ("IFCI", "IFCI Ltd", 61.2), ("MTARTECH", "MTAR Technologies Ltd", 2475),
          ("SKIPPER", "Skipper Ltd", 512), ("GENUSPOWER", "Genus Power Infrastructures", 336), ("ELECON", "Elecon Engineering Co", 574), ("DATAPATTNS", "Data Patterns (India) Ltd", 2890), ("APOLLO", "Apollo Micro Systems Ltd", 268)]
for k, day in enumerate(days[:9]):
    rows = [(s, f"{s} Ltd", px, 1) for s, _, px in random.sample(STOCKS, 4)] + [(a, b, c, 0) for a, b, c in random.sample(OTHERS, 14 if k == 0 else 8)]
    for i, (sym, name, prev, fno) in enumerate(rows):
        best = [19.6, 13.8, 11.2, 10.4][i % 4] if i in (4, 5, 6, 7) else random.uniform(4.6, 9.8)
        first = random.uniform(4.0, min(5.2, best))
        end = best * (random.uniform(0.15, 0.45) if i % 4 == 3 else random.uniform(0.72, 0.99))
        mins = random.choice([1, 4, 9, 16, 31, 46, 58, 95, 140, 210])
        locked = i == 4
        p_ = lambda x: round(prev * (1 + x / 100), 2)
        put(m, "moves", day=day, symbol=sym, name=name, fno=fno, usual=random.uniform(6e7, 9e8), prev=prev, open=p_(random.uniform(-0.6, 3.4)), at=f"{9 + (15 + mins) // 60:02}:{(15 + mins) % 60:02}", price=p_(first),
            hour=p_(random.uniform(first, best)) if mins <= 60 else None, high=p_(best), last=p_(best if locked else end), value=random.uniform(5e7, 2.4e9), top=p_(best if locked else 20), locked=int(locked))
    put(m, "days", day=day, first_at=at(day, "09:16:32"), read_at=at(day, "15:29:02"), rounds=150, stocks=1148, closed=1, up5=random.randint(24, 61), up10=random.randint(3, 12))
m.commit()
print("wrote", out)
