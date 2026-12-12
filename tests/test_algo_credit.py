"""The credit-trade shadow: legs valued at closes, closed like ranker.manage, and the day's pick recorded."""
import json
import math
import sqlite3
from datetime import date, datetime, timedelta

from optionselling.algo_credit import decide, ensure_tables, legs_value, score_open, scoreboard
from optionselling.config import DEFAULT
from optionselling.model import ChainFrame, ChainRow, Kind


def conn():
    c = sqlite3.connect(":memory:")
    c.row_factory = sqlite3.Row
    ensure_tables(c)
    return c


EXP = date(2026, 12, 15)
LEGS = [{"kind": "U", "strike": 26000.0, "expiry": EXP.isoformat(), "side": -1, "units": 1, "entry": 100.0},
        {"kind": "L", "strike": 26000.0, "expiry": EXP.isoformat(), "side": -1, "units": 1, "entry": 90.0}]


def frame(day, spot, ce=None, pe=None):
    rows = []
    if ce is not None:
        rows.append(ChainRow(expiry=EXP, strike=26000.0, kind=Kind.UPPER, ltp=ce))
    if pe is not None:
        rows.append(ChainRow(expiry=EXP, strike=26000.0, kind=Kind.LOWER, ltp=pe))
    return ChainFrame(ts=datetime.combine(day, datetime.min.time()).replace(hour=15, minute=35), spot=spot, rows=rows)


def test_legs_value_at_closes_and_at_expiry():
    assert legs_value(LEGS, 65, frame(date(2026, 12, 11), 26000, 80, 70), date(2026, 12, 11)) == 65 * (20 + 20)
    assert legs_value(LEGS, 65, frame(date(2026, 12, 11), 26000, 80), date(2026, 12, 11)) is None   # no put price
    # expiry day: intrinsic from the spot, no chain needed
    assert legs_value(LEGS, 65, frame(EXP, 26150), EXP) == 65 * (-(150 - 100) + 90)


def add(c, day, key, sl=-3000.0, target=2000.0, pick=0):
    c.execute("INSERT INTO algo_credit (day, key, pick, expected, min_edge, expiry, legs, multiple, capital, costs, sl_gd, "
              "target_gd) VALUES (?, ?, ?, 0.01, 0, ?, ?, 65, 150000, 100, ?, ?)",
              (day, key, pick, EXP.isoformat(), json.dumps(LEGS), sl, target))


def test_trades_close_at_target_stop_or_expiry():
    c = conn()
    add(c, "2026-12-10", "short_straddle", pick=1)
    add(c, "2026-12-10", "short_strangle", sl=-500.0, target=1e9)
    add(c, "2026-12-11", "iron_condor", target=1e9)
    assert score_open(c, date(2026, 12, 11), frame(date(2026, 12, 11), 26000, 80, 70)) == 1   # +2600-100 >= 2000
    got = {r["key"]: dict(r) for r in c.execute("SELECT * FROM algo_credit")}
    assert got["short_straddle"]["reason"] == "target" and math.isclose(got["short_straddle"]["pnl"], 2500)
    assert got["short_strangle"]["status"] == "open" and math.isclose(got["short_strangle"]["last_gd"], 2500)
    assert got["iron_condor"]["last_day"] is None                     # opened that close: valued from the next
    assert score_open(c, date(2026, 12, 14), frame(date(2026, 12, 14), 26000, 120, 100)) == 1  # -1950 <= -500
    assert score_open(c, EXP, frame(EXP, 26000)) == 1                  # the rest settle at expiry
    reasons = {r["key"]: r["reason"] for r in c.execute("SELECT * FROM algo_credit")}
    assert reasons == {"short_straddle": "target", "short_strangle": "stop", "iron_condor": "expiry"}
    board = {r["name"]: r for r in scoreboard(c)["table"]}
    assert board["ranker pick"]["closed"] == 1 and board["ranker pick"]["net"] == 2500


class FakeRanker:
    min_edge = 0.0

    def __init__(self, values):
        self.values = values

    def predict(self, rows):
        return [self.values.get(r["key"], -1.0) for r in rows]


def bars(day, n=320, spot=26000.0):
    out, d = [], day - timedelta(days=int(n * 1.5))
    while len(out) < n:
        if d.weekday() < 5:
            k = len(out)
            c = spot * (1 + 0.002 * math.sin(k / 7))
            out.append({"day": d.isoformat(), "open": c * 0.999, "high": c * 1.004, "low": c * 0.996, "close": c,
                        "vix_close": 13 + math.sin(k / 11)})
        d += timedelta(days=1)
    return [b for b in out if b["day"] < day.isoformat()]


def test_decide_records_the_six_core_trades_and_the_pick():
    from optionselling.ranker import synthetic_priced
    day = date(2026, 12, 11)
    priced = synthetic_priced(26000.0, 13.0, day, EXP, DEFAULT, seed=3)
    c = conn()
    out = decide(c, day, priced.frame, bars(day), [], frozenset(), FakeRanker({"iron_condor": 0.02, "short_straddle": 0.01}))
    assert out["pick"] == "iron_condor"
    rows = {r["key"]: dict(r) for r in c.execute("SELECT * FROM algo_credit")}
    assert len(rows) == 6 and rows["iron_condor"]["pick"] == 1 and sum(r["pick"] for r in rows.values()) == 1
    assert all(r["expiry"] == EXP.isoformat() and r["capital"] > 0 and r["sl_gd"] < 0 < r["target_gd"] for r in rows.values())
    c2 = conn()
    none = decide(c2, day, priced.frame, bars(day), [], frozenset(), FakeRanker({}))
    assert none["pick"] is None and "no trade" in none["note"]
    assert c2.execute("SELECT pick FROM algo_credit_days").fetchone()["pick"] is None
    c2.execute("INSERT INTO algo_credit_days (day, pick, note) VALUES ('2026-12-08', NULL, 'expiry day: skipped')")
    assert {r["name"]: r for r in scoreboard(c2)["table"]}["no trade"]["closed"] == 1    # a skipped day is not a decision
