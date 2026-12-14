"""The profiles' live simulators (algo_live) on made-up bars and a made-up chain priced by the estimator."""
import math
import sqlite3
from datetime import date, datetime, time, timedelta

import numpy as np
import pytest

from optionselling import algo_live as al
from optionselling.algo_auto import _join_today
from optionselling.clock import localize
from optionselling.config import DEFAULT
from optionselling.model import ChainFrame, ChainRow, Kind
from optionselling.npcore import Bars, daily_bars

DAY = date(2026, 12, 14)          # a Monday; weekly expiry on Tuesdays


def _sessions(n: int, end: date) -> list[date]:
    out, d = [], end
    while len(out) < n:
        if d.weekday() < 5:
            out.append(d)
        d -= timedelta(days=1)
    return out[::-1]


@pytest.fixture(scope="module")
def market():
    est = pytest.importorskip("optionselling.option_estimator")
    try:
        estimator = est.OptionEstimator.load()
    except Exception:
        pytest.skip("no trained option estimator")
    if al.Models().intraday is None:
        pytest.skip("no exported live models")
    rng = np.random.default_rng(5)
    days = _sessions(330, DAY - timedelta(days=1))
    c = 24000 * np.exp(np.cumsum(rng.normal(0, 0.009, len(days))))
    o = c * np.exp(rng.normal(0, 0.003, len(days)))
    h, lo = np.maximum(o, c) * 1.004, np.minimum(o, c) * 0.996
    vix = 13 + np.abs(np.cumsum(rng.normal(0, 0.3, len(days)))) % 6
    rows = [{"day": d.isoformat(), "open": a, "high": b, "low": x, "close": y, "vix_close": v}
            for d, a, b, x, y, v in zip(days, o, h, lo, c, vix)]
    minute_days = _sessions(30, DAY)
    ts, px = [], []
    level = float(c[-30])
    for d in minute_days:
        start = datetime.combine(d, time(9, 15))
        for k in range(375):
            level *= math.exp(rng.normal(0, 0.0004))
            ts.append(np.datetime64(start + timedelta(minutes=k), "m"))
            px.append(level)
    px = np.array(px)
    m1 = Bars(np.array(ts), px, px * 1.0002, px * 0.9998, px)
    v5 = Bars(m1.ts[::5], np.full(len(m1.ts[::5]), 14.0), np.full(len(m1.ts[::5]), 14.2),
              np.full(len(m1.ts[::5]), 13.8), np.full(len(m1.ts[::5]), 14.0))
    daily = _join_today(daily_bars([r["day"] for r in rows], o, h, lo, c), m1)
    clock = est.TradingClock(days)
    return {"rows": rows, "m1": m1, "vix": v5, "daily": daily, "est": estimator, "clock": clock}


def _chain(mk, now: datetime, spot: float):
    expiries = [DAY + timedelta(days=1 + 7 * k) for k in range(4)]
    rows = []
    for e in expiries:
        tau = float(mk["clock"].tau(now, e))
        for strike in np.arange(round(spot / 50) * 50 - 2000, round(spot / 50) * 50 + 2050, 50.0):
            for call in (True, False):
                p = float(mk["est"].price(np.array([spot]), np.array([strike]), tau, 14.0, call)[0])
                if p >= 0.5:
                    rows.append(ChainRow(e, float(strike), Kind.UPPER if call else Kind.LOWER, ltp=p,
                                         bid=p * 0.995, ask=p * 1.005, volume=1000))
    frame = ChainFrame(localize(now, DEFAULT), spot, rows, vix=14.0)
    book = {(r.expiry, float(r.strike), r.kind is Kind.UPPER): r for r in rows}

    class Q:
        def __init__(self, r):
            self.mid = (r.bid + r.ask) / 2
    return frame, (lambda e, k, cl: Q(book[(e, float(k), bool(cl))]) if (e, float(k), bool(cl)) in book else None), expiries


def _cut(m1: Bars, now: datetime) -> Bars:
    keep = m1.ts <= np.datetime64(now, "m")
    return Bars(m1.ts[keep], m1.o[keep], m1.h[keep], m1.l[keep], m1.c[keep])


def _step(mk, sims, now: datetime):
    m1 = _cut(mk["m1"], now)
    frame, quote, expiries = _chain(mk, now, float(m1.c[-1]))
    return al.live_step(sims, localize(now, DEFAULT), m1, mk["vix"], mk["daily"], frame, quote, expiries, mk["est"],
                        mk["clock"], mk["rows"], [], [], frozenset(), DEFAULT)


def test_profiles_and_books():
    ids = [s["id"] for s in al.sims()]
    assert [i for i in ids if "v" not in i] == ["p1", "p2", "p3", "p4", "p5i", "p5b", "p5m", "p5s", "p5n"]
    assert {i for i in ids if "v" in i} == {"p5v", "p2v2", "p3v2", "p4v2"}      # BTST v2 beside them
    for s in al.sims():
        assert al.rules_text(s)


def test_steps_take_and_manage_trades(market):
    sims = al.LiveSims(sqlite3.connect(":memory:", check_same_thread=False))
    # 09:21: the multi-day model's first slot; 15:21: the daily rules, the BTST model, condor / butterfly
    for now in (datetime.combine(DAY, time(9, 21)), datetime.combine(DAY, time(15, 21))):
        _step(market, sims, now)
    with sims.lock:
        dec = sims.conn.execute("SELECT sim, piece, text FROM live_decisions").fetchall()
    pieces = {d[1] for d in dec}
    assert {"multiday", "btst"} <= pieces, dec[:5]
    trades = sims.rows()
    by_sim = {}
    for t in trades:
        by_sim.setdefault(t["sim"], []).append(t)
    # every book keeps to its own kind of trade
    for t in by_sim.get("p5s", []):
        legs = __import__("json").loads(t["legs"])
        assert len(legs) == 1 and legs[0]["q"] < 0
    for t in by_sim.get("p5n", []):
        legs = __import__("json").loads(t["legs"])
        assert len(legs) == 1 and legs[0]["q"] > 0
    for t in by_sim.get("p5b", []) + by_sim.get("p5m", []) + by_sim.get("p5i", []):
        assert t["piece"] == {"p5b": "btst", "p5m": "multiday", "p5i": "intraday"}[t["sim"]]
    for sid in ("p2", "p3", "p4"):
        s = next(x for x in al.sims() if x["id"] == sid)
        assert len(by_sim.get(sid, [])) <= s["per_day"]
    for t in trades:
        assert t["margin"] <= al.CAPITAL + 1e-6 and t["lots"] >= 1
    # the page
    view = sims.view(DAY)
    assert len(view["sims"]) == len(al.sims()) and all("rules" in s for s in view["sims"])


def test_directional_stop_and_time_exit(market):
    sims = al.LiveSims(sqlite3.connect(":memory:", check_same_thread=False))
    now = datetime.combine(DAY, time(10, 0))
    m1 = _cut(market["m1"], now)
    spot = float(m1.c[-1])
    frame, quote, expiries = _chain(market, now, spot)
    ctx = al.Ctx(localize(now, DEFAULT), m1, {}, len(m1) - 1, spot, quote, expiries, frame, market["est"],
                 market["clock"], None, market["rows"], [], frozenset(), DEFAULT)
    e, tau = ctx.expiry(1.0)
    v = next(x for x in al.directional_variants(ctx, 1, 40.0, e, tau) if x["inst"] == "buy" and not x["trail"])
    v["pred"] = 0.3
    c = {"piece": "intraday", "rule": "test", "side": 1, "style": "intraday", "stop_atr": 1.0, "atr": 40.0,
         "last_ts": ctx.at(DAY, time(15, 15))}
    s = {"id": "t", "pieces": {}, "per_day": None, "user_limits": False}
    pos = sims._open(s, c, v, 1, ctx)
    assert pos["stop"] == pytest.approx(spot - 40.0)
    # the next minutes: Nifty falls through the stop
    later = datetime.combine(DAY, time(10, 5))
    m2 = _cut(market["m1"], later)
    low = m2.l.copy()
    low[-3:] = spot - 100
    m2 = Bars(m2.ts, m2.o, m2.h, low, m2.c)
    frame, quote, expiries = _chain(market, later, float(m2.c[-1]))
    ctx2 = al.Ctx(localize(later, DEFAULT), m2, {}, len(m2) - 1, float(m2.c[-1]), quote, expiries, frame,
                  market["est"], market["clock"], None, market["rows"], [], frozenset(), DEFAULT)
    got = sims._manage(sims.rows("id = ?", (pos["id"],))[0], ctx2)
    assert got is not None and got["reason"] == "stop"
    row = sims.rows("id = ?", (pos["id"],))[0]
    assert row["status"] == "closed" and row["costs"] > 0


def test_report_has_every_trade_detail(market):
    sims = al.LiveSims(sqlite3.connect(":memory:", check_same_thread=False))
    for hm in (time(9, 21), time(11, 1), time(13, 1), time(14, 30), time(15, 21), time(15, 28), time(15, 29)):
        _step(market, sims, datetime.combine(DAY, hm))
    rep = sims.report("p5m", {DAY.isoformat(): ["Test event"]}, DAY)
    assert rep["sessions"] == [DAY.isoformat()] and rep["events"] == {DAY.isoformat(): ["Test event"]}
    assert rep["decisions"][DAY.isoformat()] and len(rep["books"]) == len(al.sims())
    for t in rep["trades"]:
        assert t["why_in"] and t["legs"] and t["choices"] >= 1 and t["day"] == DAY.isoformat()
        if t["status"] == "closed":
            assert t["why_out"] and all(g["out"] is not None for g in t["legs"]) and t["mae"] <= min(t["gross"], 0) + 1e-6
    with pytest.raises(ValueError):
        sims.report("nope")


def test_every_book_uses_the_current_lot(market):
    sims = al.LiveSims(sqlite3.connect(":memory:", check_same_thread=False))
    for hm in (time(9, 21), time(15, 21), time(15, 28)):
        _step(market, sims, datetime.combine(DAY, hm))
    rows = sims.rows()
    assert rows
    for r in rows:
        for g in __import__("json").loads(r["legs"]):
            assert abs(g["q"]) % al.LOT == 0, (r["name"], g)


def test_half_minute_exit_check(market):
    sims = al.LiveSims(sqlite3.connect(":memory:", check_same_thread=False))
    now = datetime.combine(DAY, time(10, 0))
    m1 = _cut(market["m1"], now)
    spot = float(m1.c[-1])
    frame, quote, expiries = _chain(market, now, spot)
    ctx = al.Ctx(localize(now, DEFAULT), m1, {}, len(m1) - 1, spot, quote, expiries, frame, market["est"],
                 market["clock"], None, market["rows"], [], frozenset(), DEFAULT)
    e, tau = ctx.expiry(1.0)
    v = next(x for x in al.directional_variants(ctx, 1, 40.0, e, tau) if x["inst"] == "buy" and not x["trail"])
    v["pred"] = 0.3
    c = {"piece": "intraday", "rule": "test", "side": 1, "style": "intraday", "stop_atr": 1.0, "atr": 40.0,
         "last_ts": ctx.at(DAY, time(15, 15))}
    s = {"id": "t", "pieces": {}, "per_day": None, "user_limits": False}
    pos = sims._open(s, c, v, 1, ctx)
    half = datetime.combine(DAY, time(10, 0, 30))
    frame, quote, _ = _chain(market, half, spot - 10)          # inside the stop: stays open
    assert al.exit_check(sims, half, spot - 10, frame, quote, market["est"], market["clock"], frozenset()) == []
    assert sims.rows("id = ?", (pos["id"],))[0]["status"] == "open"
    frame, quote, _ = _chain(market, half, spot - 60)          # through the stop between two candles
    got = al.exit_check(sims, half, spot - 60, frame, quote, market["est"], market["clock"], frozenset())
    assert len(got) == 1 and got[0]["reason"] == "stop"
    row = sims.rows("id = ?", (pos["id"],))[0]
    assert row["status"] == "closed" and "half-minute check" in row["why_out"] and row["net"] < 0



class _FakeV2:
    """Stands in for the exported BTST v2 network: expects a profit from every choice, most from the least risk."""
    features = ["side", "day_move", "v2_lh_ret", "v2_lh_ret_s", "v2_room_dist", "slot_1500", "slot_1525", "risk_pct"]
    meta = {}

    def predict(self, X):
        assert X.shape[1] == len(self.features) and np.isfinite(X).all()
        return 0.5 - 0.01 * X[:, -1]


def test_btst_v2_books(market):
    sims = al.LiveSims(sqlite3.connect(":memory:", check_same_thread=False))
    sims.models = al.Models()
    sims.models.btst2 = _FakeV2()
    _step(market, sims, datetime.combine(DAY, time(15, 0)))       # the 14:59 bar: not a v2 slot
    assert not [r for r in sims.rows() if r["piece"] == "btst2"]
    _step(market, sims, datetime.combine(DAY, time(15, 1)))   # the 15:00 bar
    v2 = [r for r in sims.rows() if r["piece"] == "btst2"]
    assert {r["sim"] for r in v2} >= {"p5v", "p2v2", "p4v2"}
    out_by = int(localize(datetime(2026, 12, 15, 9, 30), DEFAULT).timestamp())
    for r in v2:
        assert r["style"] == "btst_am" and r["last_ts"] == out_by and "BTST v2 model" in r["why_in"]
    _step(market, sims, datetime.combine(DAY, time(15, 16)))
    again = [r for r in sims.rows() if r["piece"] == "btst2"]
    by_sim = {s: sum(r["sim"] == s for r in again) for s in ("p2v2", "p5v")}
    assert by_sim["p2v2"] == 1                    # one BTST a day in a profile's book
    assert by_sim["p5v"] >= 2                     # Profile 5: no count rules
    assert not [r for r in sims.rows() if r["sim"] in ("p2", "p4") and r["piece"] == "btst2"]


def test_live_engine_needs_no_pandas():
    import subprocess
    import sys
    code = ("import sys; import optionselling.algo_live, optionselling.btst_v2; "
            "bad = [m for m in ('pandas', 'torch', 'lightgbm') if m in sys.modules]; assert not bad, bad")
    subprocess.run([sys.executable, "-c", code], check=True)
