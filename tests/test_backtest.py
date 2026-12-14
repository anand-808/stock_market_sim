from datetime import date, time

import numpy as np
import pandas as pd

from optionselling.backtest import Market, OptionPath, Setup, simulate, summary
from optionselling.charges import Charges, Slippage
from optionselling.rules import Exits, Rule


class LinearOption:
    """A stand-in option worth spot - 23,900 (a call with delta 1), so every fill is easy to check."""

    def path(self, mkt, i0, i1, expiry, strike, is_call):
        sl = slice(i0, i1)
        return OptionPath(mkt.o[sl] - 23900, mkt.h[sl] - 23900, mkt.l[sl] - 23900, mkt.c[sl] - 23900,
                          np.zeros(i1 - i0, dtype=bool))


class StubEstimator:
    def strike_for_delta(self, spot, tau, vix, is_call, target, step=50.0):
        return 24000.0

    def delta(self, spot, strike, tau, vix, is_call):
        return np.asarray(1.0)


class StubClock:
    def tau(self, ts, expiry):
        return 3 / 252


def market(path_after: list[float], days: int = 2) -> Market:
    idx = []
    for d in pd.bdate_range("2026-11-02", periods=days):
        idx += list(pd.date_range(f"{d.date()} 09:15", periods=375, freq="min"))
    idx = pd.DatetimeIndex(idx)
    close = np.full(len(idx), 24000.0)
    close[31:31 + len(path_after)] = path_after
    close[31 + len(path_after):375] = path_after[-1] if path_after else 24000.0
    open_ = np.r_[24000.0, close[:-1]]
    f = pd.DataFrame({"open": open_, "high": np.maximum(open_, close), "low": np.minimum(open_, close),
                      "close": close, "atr14_5m": 20.0, "vix": 14.0}, index=idx)
    f["minute"] = ((idx - idx.normalize()) / pd.Timedelta(minutes=1) - 555).astype(int)
    return Market(f)


def setup() -> Setup:
    return Setup(est=StubEstimator(), clock=StubClock(), calendar=[date(2026, 11, 10)], prices=LinearOption(),
                 charges=Charges(), slippage=Slippage(floor=0.0, limit_share=0.0, stop_share=0.0, cheap_floor=0.0))


def one_signal_rule(exits: Exits) -> Rule:
    def long_(f):
        return pd.Series(np.arange(len(f)) == 30, index=f.index)

    def short_(f):
        return pd.Series(False, index=f.index)
    return Rule(name="t", style="intraday", long_when=long_, short_when=short_, window=(time(9, 30), time(14, 30)),
                exits=exits, max_per_day=1)


def test_target_is_filled_at_the_target_level():
    mkt = market([24010.0, 24030.0, 24055.0])        # entry at bar 31's open (24000), target 24040
    t = simulate(one_signal_rule(Exits(stop_atr=1.0, target_r=2.0, trail_after_r=None, premium_stop=None)),
                 mkt, setup())
    assert len(t) == 1
    row = t.iloc[0]
    assert row["reason"] == "target" and row["spot_in"] == 24000.0 and row["spot_out"] == 24040.0
    assert row["prem_in"] == 100.0 and row["prem_out"] == 140.0
    assert abs(row["gross"] - 40 * 65) < 1e-9
    assert abs(row["net"] - (row["gross"] - Charges().round_trip(100, 140, 65, long=True))) < 1e-9
    assert abs(row["r"] - row["net"] / (20 * 65)) < 1e-9


def test_stop_first_when_both_inside_a_bar_and_gaps_fill_at_the_open():
    mkt = market([23990.0, 23970.0])                 # falls through the stop at 23980
    t = simulate(one_signal_rule(Exits(stop_atr=1.0, target_r=2.0, trail_after_r=None, premium_stop=None)),
                 mkt, setup())
    row = t.iloc[0]
    assert row["reason"] == "stop" and row["prem_out"] == 80.0
    mkt2 = market([24000.0, 24000.0, 23950.0])
    mkt2.o, mkt2.h, mkt2.l = mkt2.o.copy(), mkt2.h.copy(), mkt2.l.copy()   # pandas 3 gives read-only views
    mkt2.o[33], mkt2.h[33], mkt2.l[33] = 23950.0, 23950.0, 23940.0   # bar 33 opens below the stop
    t2 = simulate(one_signal_rule(Exits(stop_atr=1.0, target_r=2.0, trail_after_r=None, premium_stop=None)),
                  mkt2, setup())
    assert t2.iloc[0]["reason"] == "stop" and t2.iloc[0]["prem_out"] == 50.0


def test_trailing_stop_and_time_exit():
    up = list(np.linspace(24001, 24030, 30)) + [24012.0]
    mkt = market(up)
    t = simulate(one_signal_rule(Exits(stop_atr=1.0, target_r=None, trail_after_r=1.0, trail_atr=0.5,
                                       premium_stop=None)), mkt, setup())
    row = t.iloc[0]
    assert row["reason"] == "trail" and row["spot_out"] == 24020.0   # best 24030 minus 0.5 x 20
    flat = market([24005.0])
    t2 = simulate(one_signal_rule(Exits(stop_atr=1.0, target_r=2.0, trail_after_r=None, premium_stop=None)),
                  flat, setup())
    assert t2.iloc[0]["reason"] == "time" and t2.iloc[0]["exit_ts"].time() == time(15, 15)
    s = summary(pd.concat([t, t2]))
    assert s["trades"] == 2 and s["years"] == 1
