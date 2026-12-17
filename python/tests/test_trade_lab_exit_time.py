"""Exits in the trade lab never fill after 15:27 (made-up bars, made-up option prices).

The strategy reviewer failed BTST v2 on 16 Dec 2026 for two stop exits booked at 15:29 on the entry day. The live
desk buys and sells nothing after the 15:28 minute, so a stop reached on the session's last two minutes waits for the
next session: it fills at the next open when Nifty gapped through it, and not at all when Nifty came back.
"""

from __future__ import annotations

import sys
from collections import namedtuple
from datetime import date, datetime, time
from pathlib import Path
from types import SimpleNamespace

import numpy as np
import pandas as pd

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from optionselling import trade_lab as tl  # noqa: E402
from optionselling.backtest import Market, OptionPath  # noqa: E402
from optionselling.charges import DEFAULT_CHARGES, DEFAULT_SLIPPAGE  # noqa: E402

DAYS = [date(2026, 9, 9), date(2026, 9, 10), date(2026, 9, 11)]
EXPIRY = date(2026, 9, 15)
Cand = namedtuple("Cand", "i side style stop_atr atr")


def market(drop_at: str | None, next_open: float, drop_to: float = 19_900.0) -> Market:
    """Three sessions flat at 20,000 (one-point bars); on the middle one the low touches drop_to in the bar that
    starts at drop_at and is back at 20,000 by its close; the last session opens at next_open and stays there."""
    rows = []
    for k, d in enumerate(DAYS):
        for m in range(375):
            ts = datetime.combine(d, time(9, 15)) + pd.Timedelta(minutes=m)
            px = next_open if k == 2 else 20_000.0
            lo = px - 1.0
            if k == 1 and drop_at and ts.strftime("%H:%M") == drop_at:
                lo = drop_to
            rows.append({"ts": ts, "open": px, "high": px + 1.0, "low": lo, "close": px, "minute": m, "vix": 14.0})
    f = pd.DataFrame(rows).set_index("ts")
    return Market(f)


class Prices:
    """Each option moves half a point per Nifty point from 100 at 20,000 (calls up, puts down), never below 1."""

    def path(self, mkt, a, b, expiry, strike, call):
        def px(u):
            return np.maximum(100.0 + (0.5 if call else -0.5) * (u - 20_000.0), 1.0)
        o, c = px(mkt.o[a:b]), px(mkt.c[a:b])
        hi, lo = px(mkt.h[a:b]), px(mkt.l[a:b])
        h = np.maximum.reduce([o, c, hi if call else lo])
        l = np.minimum.reduce([o, c, lo if call else hi])
        return OptionPath(o, h, l, c, np.ones(b - a, dtype=bool))


def setup():
    est = SimpleNamespace(strike_for_delta=lambda u, tau, vix, call, d: 20_000.0,
                          delta=lambda u, k, tau, vix, call: 0.5 if call else -0.5)
    return SimpleNamespace(prices=Prices(), est=est, clock=SimpleNamespace(tau=lambda ts, e: 4.0 / 365.0),
                           expiry_for=lambda ts, days: EXPIRY, slippage=DEFAULT_SLIPPAGE, charges=DEFAULT_CHARGES)


def run(mkt: Market, style: str = "btst_am") -> list[dict]:
    i = mkt.first_at_or_after(1, time(15, 0))          # the 15:00 signal on the middle session, in at 15:01
    s = setup()
    cand = Cand(i=i, side=1, style=style, stop_atr=0.5, atr=100.0)   # long, stop 50 points under 20,000
    return tl.sim_directional(mkt, s, tl.Paths(mkt, s), 0, cand)


def when(mkt: Market, i: int) -> str:
    return pd.Timestamp(mkt.ts[i]).strftime("%Y-%m-%d %H:%M")


def exits(rows: list[dict]) -> list[int]:
    """Every exit bar a row records: the main exit and each alternative exit's."""
    return [int(v) for r in rows for k, v in r.items() if k == "exit_i" or k.startswith("exit_i_")]


def test_no_exit_bar_after_1527():
    for drop in ("15:28", "15:29"):
        mkt = market(drop, next_open=20_000.0)
        rows = run(mkt)
        assert rows
        for i in exits(rows):
            assert pd.Timestamp(mkt.ts[i]).strftime("%H:%M") <= "15:27", (drop, when(mkt, i))


def test_stop_on_the_last_minutes_waits_and_lapses_when_nifty_comes_back():
    # the live desk cannot act at 15:28 or 15:29; by the next open Nifty is back above the stop, so no stop at all
    mkt = market("15:29", next_open=20_000.0)
    for r in run(mkt):
        if r["instrument"] == "buy" and not r["trail"]:
            assert r["reason"] == "time", r["reason"]
            assert when(mkt, r["exit_i"]) == "2026-09-11 09:30"


def test_stop_on_the_last_minutes_fills_at_the_next_open_when_nifty_gapped_through():
    mkt = market("15:29", next_open=19_900.0)
    for r in run(mkt):
        if r["instrument"] == "buy" and not r["trail"]:
            assert r["reason"] == "stop" and when(mkt, r["exit_i"]) == "2026-09-11 09:15"
            assert r["spot_out"] == 19_900.0                     # at the open, beyond the stop


def test_stop_at_1527_still_fills_that_day():
    mkt = market("15:27", next_open=20_000.0)
    for r in run(mkt):
        if r["instrument"] == "buy" and not r["trail"]:
            assert r["reason"] == "stop" and when(mkt, r["exit_i"]) == "2026-09-10 15:27"
            assert r["spot_out"] == 19_950.0                     # at the stop level


def test_held_two_sessions_skips_the_last_minutes_of_each():
    # BTST v1 is out by 15:15 the next session; a level touched at 15:28 on the entry day is not filled there either
    mkt = market("15:28", next_open=20_000.0)
    for i in exits(run(mkt, style="btst")):
        assert pd.Timestamp(mkt.ts[i]).strftime("%H:%M") <= "15:27", when(mkt, i)
