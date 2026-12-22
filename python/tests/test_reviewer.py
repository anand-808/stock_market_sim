"""The strategy reviewer: each check passes, warns or fails where it should (made-up trades)."""

from __future__ import annotations

import sqlite3
import sys
from datetime import date, timedelta
from pathlib import Path

import numpy as np
import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "tools"))

from optionselling import reviewer as rv  # noqa: E402

import review_result  # noqa: E402


def days(n: int, start: date = date(2021, 1, 4)) -> list[str]:
    out, d = [], start
    while len(out) < n:
        if d.weekday() < 5:
            out.append(d.isoformat())
        d += timedelta(days=1)
    return out


def book(nets, start=date(2021, 1, 4)) -> list[dict]:
    return [{"day": d, "net": float(x)} for d, x in zip(days(len(nets), start), nets)]


def status(checks: list[dict], cid: str) -> str:
    return next(c for c in checks if c["id"] == cid)["status"]


def steady(n=1200, seed=1, mean=400.0, sd=1500.0) -> list[dict]:
    return book(np.random.default_rng(seed).normal(mean, sd, n))


def test_rupees():
    assert rv.rs(1234567) == "Rs 12,34,567"
    assert rv.rs(-950) == "-Rs 950"
    assert rv.rs(float("nan")) == "n/a"


def test_choices_against_trades():
    trades = steady()
    test = trades[-150:]
    assert rv.check_choices({"trades": trades, "evidence": {"settings_tuned": 10}}, test)["status"] == rv.PASS
    assert rv.check_choices({"trades": trades, "evidence": {"settings_tuned": 10}}, test[:60])["status"] == rv.FAIL
    assert rv.check_choices({"trades": trades, "evidence": {"settings_tuned": 100}}, test)["status"] == rv.FAIL
    assert rv.check_choices({"trades": trades, "evidence": {}}, test)["status"] == rv.MISSING


def test_nearby_settings():
    ok = {"evidence": {"nearby": {"base": 100_000, "results": [80_000, 95_000, 70_000]}}}
    flip = {"evidence": {"nearby": {"base": 100_000, "results": [80_000, -5_000]}}}
    halve = {"evidence": {"nearby": {"base": 100_000, "results": [40_000]}}}
    assert rv.check_nearby(ok)["status"] == rv.PASS
    assert rv.check_nearby(flip)["status"] == rv.FAIL
    assert rv.check_nearby(halve)["status"] == rv.FAIL
    assert rv.check_nearby({})["status"] == rv.MISSING


def test_chosen_against_later():
    choose = book([500] * 100)
    res = {"periods": {"choose": ["2021-01-01", "2021-12-31"], "test": ["2022-01-01", "2022-12-31"]}}
    assert rv.check_later(res, choose, book([450] * 50))["status"] == rv.PASS
    assert rv.check_later(res, choose, book([300] * 50))["status"] == rv.WARN
    assert rv.check_later(res, choose, book([200] * 50))["status"] == rv.FAIL
    assert rv.check_later(res, choose, book([-10] * 50))["status"] == rv.FAIL
    months = {"evidence": {"later": [{"chosen": {"name": "a", "net": 60_000, "months": 60},
                                      "later": {"name": "b", "net": 4_000, "months": 4}}]}}
    assert rv.check_later(months, [], [])["status"] == rv.PASS
    assert rv.check_later({}, [], [])["status"] == rv.MISSING


def test_tries_against_luck():
    shuffled = list(np.random.default_rng(3).normal(0, 10_000, 200))
    assert rv.check_luck({"evidence": {"shuffled": {"base": 80_000, "results": shuffled}}})["status"] == rv.PASS
    assert rv.check_luck({"evidence": {"shuffled": {"base": 5_000, "results": shuffled}}})["status"] == rv.FAIL
    assert rv.check_luck({"evidence": {"lead": {"kept": False, "note": "gone"}}})["status"] == rv.FAIL
    assert rv.check_luck({})["status"] == rv.MISSING


def test_seeds():
    assert rv.check_seeds({"evidence": {"seeds": {"results": [90, 100, 110, 105, 95]}}})["status"] == rv.PASS
    assert rv.check_seeds({"evidence": {"seeds": {"results": [40, 100, 110, 105, 95]}}})["status"] == rv.WARN
    assert rv.check_seeds({"evidence": {"seeds": {"results": [-50, 100, 200, 105, 95]}}})["status"] == rv.FAIL
    assert rv.check_seeds({"evidence": {"seeds": {"results": [-5, -1, 2, -3, 1]}}})["status"] == rv.FAIL
    assert rv.check_seeds({"evidence": {"seeds": {"min": 144_727, "max": 303_306, "base": 239_859}}})["status"] == rv.WARN


def test_concentration():
    assert rv.check_concentration(steady())["status"] == rv.PASS
    lucky = book([-100] * 300 + [40_000] * 2)    # two big trades carry a losing book
    assert rv.check_concentration(lucky)["status"] == rv.FAIL
    assert rv.check_concentration(book([1] * 5))["status"] == rv.MISSING


def test_bootstrap():
    calm = book(np.random.default_rng(2).normal(400, 300, 600))
    wild = book(np.random.default_rng(2).normal(100, 6000, 600))
    assert rv.check_bootstrap(calm, 25_000, runs=2000)["status"] == rv.PASS
    assert rv.check_bootstrap(wild, 25_000, runs=2000)["status"] == rv.FAIL
    assert rv.check_bootstrap(calm, None, runs=500)["status"] == rv.MISSING
    a = rv.check_bootstrap(wild, 25_000, runs=500)
    assert a == rv.check_bootstrap(wild, 25_000, runs=500)   # seeded: the same answer every time


def test_lookahead():
    assert rv.check_lookahead({"evidence": {"shifted": {"base": 100, "shifted": 40}}})["status"] == rv.PASS
    assert rv.check_lookahead({"evidence": {"shifted": {"base": 100, "shifted": 140}}})["status"] == rv.FAIL


def leg_trade(net, costs, legs, **kw):
    return {"day": kw.pop("day", "2026-09-01"), "net": net, "costs": costs, "legs": legs, "qty": 65, **kw}


def test_slippage_and_costs():
    legs = [{"q": -65, "in": 150.0, "out": 120.0}]
    # model slippage: entry 0.45 + exit 0.36 points, x 65 = Rs 52.65
    assert abs(rv.trade_slippage(leg_trade(1000, 70, legs)) - 0.81 * 65) < 1e-9
    stop = leg_trade(-1000, 70, [{"q": -65, "in": 150.0, "out": 200.0}], reason="stop")
    assert abs(rv.trade_slippage(stop) - (0.45 + 2.4) * 65) < 1e-9
    good = [leg_trade(1000, 70, legs)] * 20
    thin = [leg_trade(40, 70, legs)] * 20
    assert rv.check_double_slippage(good)["status"] == rv.PASS
    assert rv.check_double_slippage(thin)["status"] == rv.FAIL
    assert rv.check_costs(good)["status"] == rv.PASS
    assert rv.check_costs([leg_trade(30, 70, legs)] * 5)["status"] == rv.FAIL
    assert rv.check_costs([leg_trade(50, 70, legs)] * 5)["status"] == rv.WARN   # fine at 1.5x, not at 2x


def test_gaps_on_each_trades_own_open():
    # many stocks, or a stop on the trade's own result: each trade brings its open in the units of its stop
    t = {"day": "2026-01-05", "exit_day": "2026-01-06", "overnight": True, "reason": "stop", "side": 1, "stop": -5000.0, "open": -7000.0, "net": -7100.0, "gap_tolerance": 1.0}
    assert rv.check_gaps([dict(t, spot_out=-7000.0)], None)["status"] == rv.PASS
    assert rv.check_gaps([dict(t, spot_out=-5000.0)], None)["status"] == rv.FAIL
    assert rv.check_gaps([dict(t, overnight=False), dict(t, reason="time")], None)["status"] == rv.PASS


def test_gaps_through_stops():
    base = {"overnight": True, "reason": "stop", "side": 1, "stop": 24_000.0, "day": "2026-09-01", "exit_day": "2026-09-02"}
    opens = {"2026-09-02": 23_900.0}
    honest = dict(base, spot_out=23_890.0)        # gapped below the stop, booked at the open or worse
    flattered = dict(base, spot_out=23_998.0)     # gapped below the stop, booked at the stop
    assert rv.check_gaps([honest], opens)["status"] == rv.PASS
    assert rv.check_gaps([flattered], opens)["status"] == rv.FAIL
    short = dict(base, side=-1, stop=23_800.0, spot_out=23_805.0)   # a short stopped above; opened at 23,900
    assert rv.check_gaps([short], opens)["status"] == rv.FAIL
    assert rv.check_gaps([honest], None)["status"] == rv.MISSING


def test_fill_timing():
    ok = {"day": "2026-09-01", "entry_ts": "2026-09-01T15:01", "exit_ts": "2026-09-02T09:30", "signal_ts": "2026-09-01T15:00"}
    late = dict(ok, exit_ts="2026-09-01T15:29")
    same = dict(ok, signal_ts="2026-09-01T15:01")
    assert rv.check_timing([ok])["status"] == rv.PASS
    assert rv.check_timing([late])["status"] == rv.FAIL
    assert rv.check_timing([same])["status"] == rv.FAIL
    assert rv.check_timing([dict(ok, signal_ts=None)])["status"] == rv.WARN


def test_size_and_marks():
    assert rv.check_size([{"margin": 300_000, "qty": 65}], 250_000)["status"] == rv.FAIL
    assert rv.check_size([{"margin": 100_000, "qty": 65, "minute_volume": 10_000}], 250_000)["status"] == rv.PASS
    assert rv.check_size([{"margin": 100_000, "qty": 650, "minute_volume": 10_000}], 250_000)["status"] == rv.FAIL
    spread = {"day": "2026-09-01", "net": -9_000, "costs": 100, "max_loss": 6_000, "legs": [{"q": -65, "in": 100}, {"q": 65, "in": 10}]}
    assert rv.check_marks([spread])["status"] == rv.FAIL
    assert rv.check_marks([dict(spread, net=-6_050)])["status"] == rv.PASS
    bought = {"day": "2026-09-01", "net": -2_000, "costs": 50, "legs": [{"q": 65, "in": 20.0}]}   # can lose at most 1,300
    assert rv.check_marks([bought])["status"] == rv.FAIL
    assert rv.check_marks([{"day": "x", "net": 1, "legs": [{"q": -65, "in": 1}]}])["status"] == rv.PASS


def test_measured_slippage_and_verdict():
    trades = [leg_trade(300, 70, [{"q": -65, "in": 150.0, "out": 120.0}])] * 200
    fills = {"all": {"n": 400, "with_quote": 400, "model_slip": 0.4, "touch_slip": 0.6, "shortfall": 0.1, "shortfall_rs": 400 * 0.1 * 65},
             "fills_per_trade": 2.0}
    c = rv.check_measured({"fills": fills}, trades)
    assert c["status"] == rv.PASS and c["numbers"]["extra_per_trade"] == pytest.approx(13.0)  # Rs 13 a trade
    fills["all"]["shortfall_rs"] = 400 * 1.0 * 65   # Rs 130 a trade worse than the model
    assert rv.check_measured({"fills": fills}, trades)["status"] == rv.FAIL
    assert rv.check_measured({}, trades)["status"] == rv.MISSING

    assert rv.verdict([{"status": rv.PASS}, {"status": rv.WARN}]) == rv.WARN
    assert rv.verdict([{"status": rv.PASS}, {"status": rv.MISSING}]) == "incomplete"
    assert rv.verdict([{"status": rv.MISSING}, {"status": rv.FAIL}]) == rv.FAIL
    assert rv.verdict([{"status": rv.PASS}]) == rv.PASS


def test_review_writes_and_gates(tmp_path):
    result = {"name": "made up", "capital": 250_000, "acceptable_fall": 60_000, "trades": steady(),
              "periods": {"choose": ["2021-01-01", "2024-12-31"], "test": ["2025-01-01", "2026-12-31"]},
              "evidence": {"settings_tuned": 5, "shifted": {"base": 1, "shifted": 0}}}
    out = rv.review(result, bootstrap_runs=500)
    assert out["verdict"] in ("incomplete", rv.WARN, rv.FAIL)
    assert sum(out["counts"].values()) == 16
    j, m = rv.write(out, tmp_path / "made_up")
    assert j.exists() and "# Strategy review: made up" in m.read_text()
    said = []
    assert rv.gate(result, tmp_path / "again", say=said.append) == (rv.review(result)["verdict"] != rv.FAIL)
    assert said and said[0].startswith("review of made up")


def test_fills_summary_reads_the_desk_table(tmp_path):
    """The same table dcore::fills writes: practice fills and undone exits are left out."""
    db = tmp_path / "desk.db"
    con = sqlite3.connect(db)
    con.executescript("""CREATE TABLE fills (id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, underlying TEXT,
        book TEXT NOT NULL, source TEXT NOT NULL, trade TEXT, phase TEXT NOT NULL, reason TEXT, kind TEXT, strike REAL,
        expiry TEXT, side INTEGER NOT NULL, qty INTEGER NOT NULL, expected REAL, mid REAL, bid REAL, ask REAL,
        filled REAL NOT NULL, model_slip REAL, stop INTEGER NOT NULL DEFAULT 0);""")
    rows = [
        (1, "p2", "paper", "7", "entry", -1, 65, 100.0, 100.0, 99.5, 100.5, 99.7, 0.3),
        (2, "p2", "paper", "7", "exit", 1, 65, 80.0, 80.0, 79.5, 80.5, 80.24, 0.24),
        (3, "simlab", "paper", "S0001/L0001", "exit", -1, 75, 10.0, 10.0, 9.8, 10.2, 10.0, 0.0),
        (4, "simlab", "paper", "S0001/L0001", "undo", -1, 75, 10.0, 10.0, 9.8, 10.2, 10.0, 0.0),
        (5, "simlab", "practice", "S0002/L0002", "entry", 1, 75, 10.0, None, None, None, 10.0, 0.0),
    ]
    con.executemany("INSERT INTO fills (ts, book, source, trade, phase, side, qty, expected, mid, bid, ask, filled, model_slip) "
                    "VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)", rows)
    con.commit()
    con.close()
    s = review_result.fills_summary(db)
    assert s["all"]["n"] == 2 and s["all"]["with_quote"] == 2
    assert s["all"]["shortfall"] == pytest.approx((0.2 + 0.26) / 2)
    assert s["all"]["shortfall_rs"] == pytest.approx((0.2 + 0.26) * 65)
    assert s["fills_per_trade"] == 2.0
    assert review_result.fills_summary(db, "simlab")["all"]["n"] == 0


def test_btst_v2_report_adapter():
    """The adapter reads the BTST v2 report in the repository and the review runs end to end."""
    res = review_result.btst_v2(ROOT / "reports" / "btst_v2" / "data.json")
    assert len(res["trades"]) > 1000
    cards = [t for t in res["trades"] if t.get("legs")]
    assert len(cards) == 59 and all(t["overnight"] and t["costs"] is not None for t in cards)
    out = rv.review(res, bootstrap_runs=300)
    assert sum(out["counts"].values()) == 16
    assert status(out["checks"], "costs") == rv.PASS


def test_multiday_v2_evidence():
    out = rv.review(review_result.multiday_v2(None), bootstrap_runs=100)
    assert status(out["checks"], "tries_vs_luck") == rv.FAIL
    assert status(out["checks"], "concentration") == rv.MISSING   # the trade list is on the laptop
