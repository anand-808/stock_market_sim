"""Golden data for the misc crate: desk login hashes and files, Telegram message texts and payloads, the
order-flow footprint (seeded demo sessions), the algo risk book, and the numpy indicator panel, model inputs
and rule signals on synthetic minutes and on the shipped real daily history.

Run from the repo root: python3 -I python/golden/gen_misc.py [out.json]
"""
import json
import math
import random
import sys
from datetime import date, datetime, timedelta, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "python"))
sys.path.insert(0, str(Path(__file__).resolve().parent))

import numpy as np  # noqa: E402

from optionselling import algo_risk, desk_login, footprint, live_models, notify, npcore, nprules  # noqa: E402
from optionselling.trained import history_bars  # noqa: E402

out: dict = {}


# ---- desk login ------------------------------------------------------------------------------------
salt = bytes(range(16))
login = {"hashes": []}
for pw, it in [("correct horse battery", 1000), ("pässwörd-ünïcode", 2500), ("x", 1), ("12345678", 600_000)]:
    login["hashes"].append({"password": pw, "iterations": it, "salt": salt.hex(),
                            "hash": desk_login.hash_password(pw, it, salt)})
login_file = Path("/tmp/gen_misc_login.json")
desk_login.save_login("Desk_User", "a python password", login_file, env={}, iterations=3000)
login["python_file"] = login_file.read_text()
login["python_file_password"] = "a python password"
login["verify_cases"] = [[pw, stored, desk_login.verify_password(pw, stored)] for pw, stored in [
    ("a", "pbkdf2_sha256$5$00ff$" + "00" * 32), ("x", login["hashes"][2]["hash"]),
    ("x", login["hashes"][2]["hash"].replace("$1$", "$ 1 $")), ("x", login["hashes"][2]["hash"].replace("$1$", "$1_0$")),
    ("x", "pbkdf2_sha256$0$00$00"), ("x", "pbkdf2_sha256$-1$00$00"), ("x", "pbkdf2_sha256$1$zz$00"),
    ("x", "pbkdf2_sha256$1$0$00"), ("x", "pbkdf2_sha256$1$00 11$00"), ("x", "pbkdf2_sha256$1$00$00$"),
]]
login["say"] = [[s, desk_login._say(s)] for s in (0.0, 0.2, 1.0, 59.0, 59.5, 60.0, 61.0, 119.2, 3600.0, 3599.5, 7322.0)]
login["cookies"] = [[h, desk_login.cookie_token(h)] for h in (None, "", "desk_session=", "a=1; desk_session=abc; b=2",
                                                             "desk_session=x=y", " desk_session = q", "other=1")]
out["login"] = login


# ---- notifications -------------------------------------------------------------------------------
def rec(action, trade_id="R7", ts="2026-12-09T10:05:00+05:30", **detail):
    return {"ts": ts, "trade_id": trade_id, "action": action, "detail": detail}


records = [
    rec("place", strategy="short_strangle", family="selling", holding="overnight", net_premium=12345.678, sl=-2500, target=4000.5),
    rec("place", strategy="iron_fly", family="selling", holding="intraday", net_premium="12", sl=None, target="x"),
    rec("exit", reason="target", gd=-1234.5),
    rec("exit", reason="sl", gd=0.4),
    rec("exit", reason="sl", gd=-0.4),
    rec("alert", reason="delta drift 0.31"),
    rec("safe_exit_armed", gd=2500.0),
    rec("underlying_sl", old=24000, new=24100.25, reason="trail"),
    rec("sl", old=-800, new=0, reason="trail"),
    rec("target", old=1000.0, new=1500.0, reason="extend"),
    rec("book", reason="half at 50%"),
    rec("milestone", milestone="1R"),
    rec("hedge"),
    rec("abandon", reason="  "),
    rec("refused", trade_id=None, strategy="long_put", reasons=["cap", 3, None]),
    rec("refused", trade_id=None, strategy="long_put", reasons=[]),
    rec("news_alert", trade_id=None, headline="RBI surprise", topic="rates", importance=3, paused_until="2026-12-09T12:00:00",
        actions=[1, 2, 3]),
    rec("news_alert", trade_id=None, headline="x", topic="y", importance=None, paused_until=None),
    rec("overnight_plan", plan="hold", reason="theta"),
    rec("generator", trade_id=None, payoff="shutdown", exited=["R1"]),
    rec("generator", trade_id=None, payoff="shutdown", reason="loss", exited=None),
    rec("generator", trade_id=None, payoff="resume"),
    rec("generator", trade_id=None, payoff="daily_loss_limit", day_gd=-7500.25, limit=7500, exited=["a", "b"]),
    rec("generator", trade_id=None, payoff="proposed", top=[{"label": "fwd", "score": 0.4251}, {"label": "b"}]),
    rec("generator", trade_id=None, payoff="proposed", top=[]),
    rec("generator", trade_id=None, payoff="refused", reasons=["cool-off", "cap"]),
    rec("generator", trade_id=None, payoff="other"),
    rec("place", ts="not a time", strategy="s"),
    rec("place", ts=None, strategy="s"),
    rec("exit", ts="2026-12-09 15:29", reason=True, gd=1e7),
    {"action": "alert"},
    {"action": "mode", "detail": {}},
]
note = {"describe": [[r, list(notify.describe(r)) if notify.describe(r) else None] for r in records]}
note["n"] = [[v, spec, notify._n(v, spec)] for v, spec in [(1234.5, ",.0f"), (-1234.5, ",.0f"), (2.5, ",.0f"), (1e9 + 0.5, ",.0f"),
                                                         (-0.3, "+,.0f"), (0.0, "+,.0f"), (0.425, ".2f"), ("3.14159", ".2f"),
                                                         (None, ",.0f"), ("abc", ",.0f"), (True, ",.0f"), ("-inf", ",.0f"),
                                                         ("nan", ",.0f"), (123456789.987, ",.0f")]]
note["payloads"] = [
    json.dumps({"chat_id": "77", "text": "Option selling desk · héllo \"quoted\" – ok"[: notify.MAX_TEXT],
                "disable_web_page_preview": True}),
    json.dumps({"timeout": 25, "allowed_updates": ["message"], "offset": 12}),
]
tg_file = Path("/tmp/gen_misc_telegram.json")
notify.save_telegram("123:ABC", -100987654321, tg_file, env={}, categories=["trades", "news", "algo"])
note["settings_file"] = tg_file.read_text()


class _NoClient:
    def send_message(self, chat_id, text):
        return {}


n = notify.Notifier(_NoClient(), "-100987654321", categories={"trades", "alerts"}, sync=True)
n.notify("trades", "one")
st = n.status()
st["last_sent_at"] = None
note["status"] = st
out["notify"] = note


# ---- footprint -------------------------------------------------------------------------------------
IST = timezone(timedelta(hours=5, minutes=30))
fp = {"views": [], "td": []}
for seed, tz, minutes in [(3, None, 118), (7, IST, 118), (11, None, 200), (21, IST, 75)]:
    book = footprint.demo_book(date(2026, 12, 9), IST if tz else None, seed=seed, minutes=minutes)
    case = {"seed": seed, "tz": tz is not None, "minutes": minutes, "views": [],
            "instruments": book.instruments(), "last": book.last_price(footprint.DEMO_CODE)}
    for tf, row, count, ratio, stack in [(5, None, 12, 3.0, 3), (1, None, 30, 3.0, 3), (15, 1.0, 12, 2.0, 2),
                                         (30, None, 60, 1.0, 3), (60, 0.25, 5, 4.0, 2), (7, None, 12, 3.0, 3),
                                         (3, 2.5, 100, 3.0, 4)]:
        v = book.view(footprint.DEMO_CODE, tf, row, count, ratio, stack)
        case["views"].append({"args": [tf, row, count, ratio, stack], "view": v})
    fp["views"].append(case)
rng = random.Random(5)
for _ in range(2000):
    x = rng.uniform(0.5, 3.0) if rng.random() < 0.7 else rng.uniform(0, 1e5) * 10 ** -rng.randint(0, 6)
    td = timedelta(seconds=x)
    fp["td"].append([x, td.days * 86_400_000_000 + td.seconds * 1_000_000 + td.microseconds])
fp["auto_row"] = [[lo, hi, footprint.auto_row(lo, hi)] for lo, hi in [
    ([100.0], [101.0]), ([24000.0] * 3, [24030.0, 24020.0, 24180.0]), ([10.0, 10.5], [10.2, 10.6]),
    ([1.0] * 4, [2000.0, 1.5, 1.2, 9000.0]), ([5.0, 5.0], [5.0, 5.0])]]
fp["classify"] = [[a, b, c, d, e, footprint.classify(a, b, c, d, e)] for a, b, c, d, e in [
    (100.5, 100.0, 100.5, None, 0), (100.25, 100.0, 100.5, None, 1), (100.25, 100.0, 100.5, 100.25, -1),
    (100.0, 0.0, 100.5, 99.0, 0), (100.0, 100.5, 100.0, 101.0, 0), (99.0, None, 100.0, None, 1)]]
out["footprint"] = fp


# ---- algo risk ----------------------------------------------------------------------------------------
def plan(**kw):
    base = dict(source="r", style="intraday", side=1, buying=True, premium=100.0, loss_per_unit=10.0,
                gain_per_unit=20.0, expected_r=0.2)
    base.update(kw)
    return algo_risk.TradePlan(**base)


def plan_json(p):
    return {"source": p.source, "style": p.style, "side": p.side, "buying": p.buying, "premium": p.premium,
            "loss_per_unit": p.loss_per_unit, "gain_per_unit": p.gain_per_unit, "lot_size": p.lot_size,
            "margin_per_lot": p.margin_per_lot, "expected_r": p.expected_r,
            "until": p.until.isoformat() if p.until else None}


def risk_replay(book, rr):
    events = [algo_risk.EventTime(datetime(2026, 12, 16, 14, 0), "RBI policy", 3),
              algo_risk.EventTime(datetime(2026, 12, 18, 0, 30), "FOMC", 3),
              algo_risk.EventTime(datetime(2026, 12, 17, 11, 0), "CPI", 2)]
    steps = []
    now = datetime(2026, 12, 14, 9, 30)
    for i in range(400):
        now += timedelta(minutes=rr.choice([7, 13, 45, 90, 300, 1000]))
        style = rr.choice(["intraday", "intraday", "btst", "swing"])
        p = plan(source=f"s{i % 7}", style=style, buying=rr.random() < 0.7, premium=round(rr.uniform(20, 400), 2),
                 loss_per_unit=round(rr.uniform(1, 40), 2), gain_per_unit=round(rr.uniform(0, 90), 2),
                 margin_per_lot=rr.choice([0.0, 0.0, 60_000.0, 130_000.0]), expected_r=round(rr.uniform(-0.2, 0.5), 3),
                 until=now + timedelta(hours=rr.choice([2, 20, 50])) if rr.random() < 0.6 else None)
        ok, why = book.check(p, now, events)
        lots = book.lots(p)
        step = {"now": now.isoformat(), "plan": plan_json(p), "ok": ok, "why": why, "lots": lots}
        if ok and rr.random() < 0.8:
            lots_arg = None if rr.random() < 0.7 else 1
            book.opened(p, now, lots_arg)
            step["opened"] = [lots_arg]
        if book.open_styles and rr.random() < 0.4:
            s = rr.choice(book.open_styles + ["nothing"])
            net = round(rr.gauss(-200, 4000), 2)
            book.closed_trade(s, net, now)
            step["closed"] = [s, net]
        step["equity"] = book.equity()
        step["peak"] = book.peak
        step["open_margins"] = list(book.open_margins)
        steps.append(step)
    return steps


rr = random.Random(9)
steps = risk_replay(algo_risk.AlgoRiskBook(algo_risk.RiskLimits(capital=300_000.0, max_daily_loss=0.025)), rr)
choose_cases = []
for i in range(40):
    bk = algo_risk.AlgoRiskBook()
    plans = [plan(source=f"c{j}", expected_r=rr.choice([-0.1, 0.1, 0.2, 0.2, 0.3]), gain_per_unit=rr.choice([15.0, 20.0, 30.0]))
             for j in range(rr.randint(1, 6))]
    best, reasons = algo_risk.choose(plans, bk, datetime(2026, 12, 14, 10, 0))
    choose_cases.append({"plans": [plan_json(p) for p in plans], "best": best.source if best else None,
                         "reasons": [list(r) for r in reasons]})
# more open at once: two intraday and two BTST positions (max_intraday_open, max_btst_open)
wide = algo_risk.RiskLimits(capital=500_000.0, max_intraday_trades=8, max_btst_trades=3, max_intraday_open=2,
                            max_btst_open=2, max_multiday_open=2, max_daily_loss=0.2, max_weekly_loss=0.4,
                            pause_drawdown=0.5, max_total_margin_share=3.0)
wide_steps = risk_replay(algo_risk.AlgoRiskBook(wide), random.Random(11))
out["algo_risk"] = {"limits": algo_risk.RiskLimits(capital=300_000.0, max_daily_loss=0.025).to_dict(), "steps": steps,
                    "choose": choose_cases, "wide_limits": wide.to_dict(), "wide_steps": wide_steps}


# ---- numpy rule core -------------------------------------------------------------------------------------
from test_indicators import minute_bars  # noqa: E402
from optionselling.indicators import feature_frame  # noqa: E402
from optionselling.features import model_inputs  # noqa: E402


def minutes_of(index) -> list[int]:
    return [int(x) for x in np.asarray(index.values, dtype="datetime64[m]").astype(np.int64)]


def rle_nan(v):
    """Runs [start, end) of non-finite values."""
    bad = ~np.isfinite(v)
    runs, i = [], 0
    while i < len(v):
        if bad[i]:
            j = i
            while j < len(v) and bad[j]:
                j += 1
            runs.append([i, j])
            i = j
        else:
            i += 1
    return runs


def summary(v, step):
    v = np.asarray(v, dtype=float)
    fin = np.isfinite(v)
    idx = sorted(set(range(0, len(v), step)) | set(range(max(0, len(v) - 12), len(v))))
    return {"n": len(v), "nan_runs": rle_nan(v), "sum": float(np.sum(v[fin])),
            "abs_sum": float(np.sum(np.abs(v[fin]))),
            "sample": [[i, float(v[i]) if fin[i] else None] for i in idx]}


def bars_json(df, decimals):
    return {"ts": minutes_of(df.index), "o": [round(float(x), decimals) for x in df.open],
            "h": [round(float(x), decimals) for x in df.high], "l": [round(float(x), decimals) for x in df.low],
            "c": [round(float(x), decimals) for x in df.close]}


def np_bars(j):
    return npcore.Bars(np.array(j["ts"], dtype="datetime64[m]"), j["o"], j["h"], j["l"], j["c"])


def signal_lists(p, b):
    res = {}
    for name, fn in nprules.SIGNALS.items():
        lo, sh = fn(p, b)
        res[name] = [np.flatnonzero(lo).tolist(), np.flatnonzero(sh).tolist()]
    return res


core = {}
# A: 25 synthetic days with a gap, prices rounded to the paisa, VIX 5-minute bars
m1 = minute_bars(days=25, seed=3)
m1 = m1.drop(m1.index[(m1.index.date == m1.index[400].date()) & (m1.index.minute % 7 == 0)])
m1[["open", "high", "low", "close"]] = m1[["open", "high", "low", "close"]].round(2)
five = m1.resample("5min").agg({"open": "first", "high": "max", "low": "min", "close": "last"}).dropna()
vx = (five / 1000.0 + 12.0).round(4)
a_json, v_json = bars_json(m1, 2), bars_json(vx, 4)
b = np_bars(a_json)
vb = np_bars(v_json)
days_left = np.linspace(5, 0.5, len(b))
p = npcore.feature_panel(b, vb)
xi = npcore.model_inputs(p, b, days_left=days_left)
# the Python test's own check, on these inputs: numpy panel against the pandas one
f = feature_frame(m1, vx)
fx = model_inputs(f, days_left=days_left)
assert list(p) == list(f.columns) and list(xi) == list(fx.columns)
worst = 0.0
for col in f.columns:
    a_, b_ = f[col].to_numpy(float), p[col]
    assert (np.isnan(a_) == np.isnan(b_)).all(), col
    both = ~np.isnan(a_)
    if both.any():
        worst = max(worst, float((np.abs(a_[both] - b_[both]) / np.maximum(1.0, np.abs(a_[both]))).max()))
core["A"] = {"bars": a_json, "vix": v_json, "days_left": [days_left[0], days_left[-1]],
             "columns": list(p), "input_columns": list(xi), "pandas_max_rel": worst,
             "panel": {k: summary(v, 53) for k, v in p.items()},
             "inputs": {k: summary(v.astype(float), 53) for k, v in xi.items()},
             "signals": signal_lists(p, b)}

# B: 8 synthetic days with the real daily history (days before the first minute day) as the daily bars
hist = history_bars()
m8 = minute_bars(days=8, seed=4)
m8[["open", "high", "low", "close"]] = m8[["open", "high", "low", "close"]].round(2)
first_day = str(m8.index[0].date())
hb = [h for h in hist if h["day"] < first_day]
bj = bars_json(m8, 2)
b8 = np_bars(bj)
daily = npcore.daily_bars(np.array([h["day"] for h in hb], dtype="datetime64[D]"), [h["open"] for h in hb],
                          [h["high"] for h in hb], [h["low"] for h in hb], [h["close"] for h in hb])
p8 = npcore.feature_panel(b8, None, daily=daily)
core["B"] = {"bars": bj, "history_before": first_day, "columns": list(p8),
             "panel": {k: summary(v, 41) for k, v in p8.items() if k.endswith("_d")},
             "signals": signal_lists(p8, b8)}

# C: indicators on the whole real daily history
dall = npcore.daily_bars(np.array([h["day"] for h in hist], dtype="datetime64[D]"), [h["open"] for h in hist],
                         [h["high"] for h in hist], [h["low"] for h in hist], [h["close"] for h in hist])
core["C"] = {"n": len(hist), "indicators": {k: summary(v, 37) for k, v in npcore.indicator_set(dall, "d").items()}}

# D: the real daily history as one bar a day at 09:15, through the whole minute panel and the rules
ts_d = np.array([h["day"] for h in hist], dtype="datetime64[D]").astype("datetime64[m]") + np.timedelta64(555, "m")
bd = npcore.Bars(ts_d, [h["open"] for h in hist], [h["high"] for h in hist], [h["low"] for h in hist],
                 [h["close"] for h in hist])
pd_ = npcore.feature_panel(bd, None)
xd = npcore.model_inputs(pd_, bd)
core["D"] = {"columns": list(pd_), "panel": {k: summary(v, 97) for k, v in pd_.items()},
             "inputs": {k: summary(v.astype(float), 97) for k, v in xd.items()},
             "signals": signal_lists(pd_, bd)}

# small pieces
xg = np.array([np.nan, 1.0, 2.0, np.nan, np.nan, 5.0, 4.0, np.nan, 3.0])
core["ewm_gaps"] = [None if np.isnan(v) else float(v) for v in npcore._ewm_alpha(xg, 0.3, 2)]
import pandas as pd  # noqa: E402
core["ewm_gaps_pandas"] = [None if np.isnan(v) else float(v)
                           for v in pd.Series(xg).ewm(alpha=0.3, adjust=False, min_periods=2).mean().to_numpy()]
rq = np.array([3.0, np.nan, 1.0, 4.0, 1.0, 5.0, np.nan, 9.0, 2.0, 6.0, 5.0, 3.0, 5.0])
core["rolling_quantile"] = [None if np.isnan(v) else float(v) for v in nprules._rolling_quantile(rq, 5, 2, 0.3)]
out["npcore"] = core

# wilder and supertrend (plain-float loops now) on a series with a gap, every value
rw = np.random.default_rng(21)
cw = 25000 + np.cumsum(rw.normal(0, 6, 600))
hw, lw = cw + rw.uniform(0, 8, 600), cw - rw.uniform(0, 8, 600)
cw[[0, 1, 2, 300, 301]] = np.nan
core["exact"] = {"c": [None if np.isnan(v) else float(v) for v in cw], "h": hw.tolist(), "l": lw.tolist(),
                 "wilder": [None if np.isnan(v) else float(v) for v in npcore.wilder(cw, 14)],
                 "wilder_gap": [None if np.isnan(v) else float(v) for v in npcore.wilder(np.where(np.arange(600) == 7, np.nan, cw), 14)]}
st = npcore.supertrend(hw, lw, np.where(np.isnan(cw), hw, cw), 10, 3.0)
core["exact"]["supertrend"] = {k: [None if np.isnan(v) else float(v) for v in a] for k, a in st.items()}


# ---- live models: predictions of the four shipped models on seeded rows with NaNs, zeros and infinities -------
def model_rows(m, rng, n):
    k = len(m.features)
    if isinstance(m, live_models.TreeModel):
        X = rng.normal(0, 1, (n, k))
        for j in range(k):                      # around the thresholds the trees split this feature at
            thr = m.thr[m.feat == j]
            if len(thr):
                pick = thr[rng.integers(0, len(thr), n)]
                X[:, j] = np.round(pick * (1 + rng.choice([0.0, 0.0, 1e-3, -1e-3, 0.05, -0.05], n)), 6)
                exact = rng.random(n) < 0.3
                X[exact, j] = pick[exact]       # exactly at the threshold: the <= side
    else:
        net = m.nets[0]
        X = np.round(net["mean"] + net["std"] * rng.normal(0, 1.5, (n, k)), 5)
        X[rng.random((n, k)) < 0.01] = np.inf
        X[rng.random((n, k)) < 0.01] = -np.inf
    X[rng.random((n, k)) < 0.08] = np.nan
    X[rng.random((n, k)) < 0.06] = 0.0
    X[0] = np.nan
    X[1] = 0.0
    return X


def jnum(v):
    v = float(v)
    return None if math.isnan(v) else ("inf" if v == math.inf else ("-inf" if v == -math.inf else v))


lm = {}
for i, name in enumerate(["intraday", "btst", "btst_v2", "multiday"]):
    m = live_models.load(name)
    X = model_rows(m, np.random.default_rng(100 + i), 220)
    pred = m.predict(X)
    one = [float(m.predict(X[r:r + 1])[0]) for r in range(5)]
    lm[name] = {"kind": m.meta["kind"], "features": m.features, "rows": [[jnum(v) for v in r] for r in X],
                "pred": pred.tolist(), "one_row": one}
out["live_models"] = lm

target = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "rust" / "golden" / "data" / "misc.json"
target.write_text(json.dumps(out, separators=(",", ":")))
print(f"wrote {target} ({target.stat().st_size / 1e6:.2f} MB); numpy vs pandas panel max rel {worst:.2e}")
