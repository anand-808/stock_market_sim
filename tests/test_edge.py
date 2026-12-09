"""Step 22: buyer edge check."""
import math
from datetime import date

import pytest

from optionselling.config import DEFAULT
from optionselling.edge import edge_check, forecast_move_points, scan_edges
from optionselling.harness import Plan, price_history, backtest, synthetic_history
from optionselling.model import Event, Kind
from optionselling.strategies import BUYING_LIBRARY
from optionselling.volatility import BaselineForecaster


def test_forecast_move_points():
    assert forecast_move_points(24000, 0.15, 1) == pytest.approx(24000 * 0.15 * math.sqrt(1 / 365) * math.sqrt(2 / math.pi))
    assert forecast_move_points(24000, 0.15, 0) == 0


def test_edge_check_fields_and_verdicts(priced):
    expiry = priced.nearest_expiry()
    strike = priced.central_strike(expiry)
    upper = edge_check(priced, Kind.UPPER, strike, expiry, 1.0, 0.13)
    row = priced.row(expiry, strike, Kind.UPPER)
    assert upper.premium == pytest.approx(row.row.ask)            # bought at the touch
    assert upper.balance_move > 0 and 0 < upper.prob_exceed < 1
    lower = edge_check(priced, Kind.LOWER, strike, expiry, 1.0, 0.13)
    assert lower.balance_move < 0
    rich = edge_check(priced, Kind.UPPER, strike, expiry, 1.0, 0.05)
    cheap = edge_check(priced, Kind.UPPER, strike, expiry, 1.0, 0.40)
    assert rich.verdict == "rich" and rich.suggestion and rich.ev_per_option < 0
    assert cheap.verdict == "cheap" and cheap.suggestion is None and cheap.ev_per_option > rich.ev_per_option
    assert cheap.ev == pytest.approx(cheap.ev_per_option * DEFAULT.unit_multiple)
    assert cheap.iv_gap == pytest.approx(cheap.iv - 0.40)


def test_iv_crush_flag(priced):
    expiry = priced.nearest_expiry()
    strike = priced.central_strike(expiry)
    ev = Event(day=priced.now.date(), category="rbi", title="Policy", importance=3, at="14:00")
    v = edge_check(priced, Kind.UPPER, strike, expiry, 1.0, 0.40, events=[ev])
    assert v.iv_crush_event == "Policy" and v.verdict == "fair" and v.suggestion
    plain = edge_check(priced, Kind.UPPER, strike, expiry, 1.0, 0.40)
    assert v.ev_per_option < plain.ev_per_option


def test_scan_edges_and_percentile(priced):
    expiry = priced.nearest_expiry()
    edges = scan_edges(priced, 1.0, 0.13, expiries=[expiry], iv_history=[0.10, 0.11, 0.12, 0.2])
    assert len(edges) == 6
    assert {e.style for e in edges} == {"atm", "itm", "otm"}
    assert all(0 <= e.iv_percentile <= 100 for e in edges)


def test_trades_flagged_cheap_beat_trades_flagged_rich():
    """Done when: in backtests, trades flagged cheap do better than trades flagged rich, after costs."""
    history = price_history(synthetic_history(date(2026, 1, 5), 48, DEFAULT, interval_minutes=30, seed=8,
                                              ratio_by_day=lambda i: 0.5 if (i // 6) % 2 == 0 else 1.8), DEFAULT)

    def tag(priced, b, ctx):
        closes = ctx["closes"]
        if len(closes) < 4:
            return "unknown"
        sigma = BaselineForecaster(3).fit([{"close": c} for c in closes[-4:]]).forecast(1)
        c = b.legs[0]
        return edge_check(priced, c.kind, c.strike, c.expiry, 0.25, sigma).verdict

    res = backtest(Plan("tagged", BUYING_LIBRARY["long_straddle"], tag=tag), history)
    groups = res.by("tag")
    assert groups["cheap"]["trades"] >= 10 and groups["rich"]["trades"] >= 10
    assert groups["cheap"]["expectancy"] > groups["rich"]["expectancy"]
    assert groups["cheap"]["expectancy"] > 0
