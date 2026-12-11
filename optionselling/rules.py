"""Trading rules: when to go long or short Nifty through one option, and how the trade is managed.

A rule reads the indicator panel (`indicators.feature_frame`) and says, at the close of a 1-minute bar,
"long now" or "short now". The trade is one option: a bought call for long and a bought put for short
(`trade="buy"`), or a sold put for long and a sold call for short (`trade="sell"`). Stops, targets and the
trailing stop are set on Nifty itself, in ATRs, so the same rule works for any strike; the option's premium
gives the profit and loss, with an extra stop on the premium as a backstop.

Six starter rules, each in an intraday version (5- and 15-minute bars, flat by 15:15), and the daily ones
in a swing version (signal on the daily close, entry at the next open, held up to five sessions):

1. RSI reversal with a trend filter     4. Supertrend flip with ADX above 20
2. EMA 9/21 cross above/below VWAP      5. 15-minute opening range breakout
3. VWAP pullback in a trend             6. Bollinger squeeze breakout

They are starting points to be tested, not recommendations: the pass gate (Phase 1.4) decides which survive.
"""
from __future__ import annotations

from dataclasses import dataclass, field, replace
from datetime import time
from typing import Callable

import numpy as np
import pandas as pd

Signal = Callable[[pd.DataFrame], pd.Series]


@dataclass(frozen=True)
class Exits:
    stop_atr: float = 1.0                 # stop on Nifty at entry -/+ stop_atr x ATR
    target_r: float | None = 2.0          # target on Nifty at target_r x the stop distance
    trail_after_r: float | None = 1.0     # trail once Nifty has moved this many stop distances in favour
    trail_atr: float = 1.0                # trailing stop this many ATRs behind the best price
    premium_stop: float | None = 0.5      # bought: exit if the premium falls by this share; sold: rises by it
    exit_by: time = time(15, 15)          # intraday: flat at this bar's open
    hold_days: int = 0                    # 0 intraday, 1 BTST, more for swing (trading sessions)
    last_day_exit: time = time(15, 15)    # multi-day: flat by this time on the last session


@dataclass(frozen=True)
class Rule:
    name: str
    style: str                            # intraday, btst or swing
    long_when: Signal
    short_when: Signal
    atr_col: str = "atr14_5m"
    window: tuple[time, time] = (time(9, 30), time(14, 30))   # decision times (bar close) allowed
    exits: Exits = field(default_factory=Exits)
    trade: str = "buy"                    # buy or sell
    delta: float = 0.5                    # |delta| of the option traded
    min_days_left: float = 1.0            # trading days to expiry at entry, at least
    max_per_day: int = 2
    description: str = ""

    def with_(self, **kw) -> "Rule":
        return replace(self, **kw)


# ---- helpers ----------------------------------------------------------------------------------

def cross_up(a: pd.Series, b: pd.Series | float) -> pd.Series:
    b_prev = b.shift(1) if isinstance(b, pd.Series) else b
    return (a > b) & (a.shift(1) <= b_prev)


def cross_down(a: pd.Series, b: pd.Series | float) -> pd.Series:
    b_prev = b.shift(1) if isinstance(b, pd.Series) else b
    return (a < b) & (a.shift(1) >= b_prev)


def first_in_day(cond: pd.Series) -> pd.Series:
    """True only at the first True of each session."""
    day = cond.index.normalize()
    return cond & (cond.astype(int).groupby(day).cumsum() == 1)


def at_close_of(f: pd.DataFrame, minutes: int) -> pd.Series:
    """True at the 1-minute bars that close a `minutes` bar (where that timeframe's values change)."""
    return (f["minute"] % minutes) == (minutes - 1)


# ---- the six starter rules (intraday) ------------------------------------------------------------

def rsi_reversal(lo: float = 35, hi: float = 65, tf: str = "5m", trend_tf: str = "15m") -> tuple[Signal, Signal]:
    def long_(f):
        return cross_up(f[f"rsi14_{tf}"], lo) & (f[f"ema21_{trend_tf}"] > f[f"ema50_{trend_tf}"])

    def short_(f):
        return cross_down(f[f"rsi14_{tf}"], hi) & (f[f"ema21_{trend_tf}"] < f[f"ema50_{trend_tf}"])
    return long_, short_


def ema_cross(tf: str = "5m") -> tuple[Signal, Signal]:
    def long_(f):
        return cross_up(f[f"ema9_{tf}"], f[f"ema21_{tf}"]) & (f["close"] > f["vwap"])

    def short_(f):
        return cross_down(f[f"ema9_{tf}"], f[f"ema21_{tf}"]) & (f["close"] < f["vwap"])
    return long_, short_


def vwap_pullback(tf: str = "5m") -> tuple[Signal, Signal]:
    def long_(f):
        above = (f["close"] > f["vwap"]).astype(float).rolling(30, min_periods=30).mean() > 0.8
        touch = (f["low"] <= f["vwap"]) & (f["close"] > f["vwap"])
        return touch & above.shift(1, fill_value=False).astype(bool) & (f[f"ema9_{tf}"] > f[f"ema21_{tf}"])

    def short_(f):
        below = (f["close"] < f["vwap"]).astype(float).rolling(30, min_periods=30).mean() > 0.8
        touch = (f["high"] >= f["vwap"]) & (f["close"] < f["vwap"])
        return touch & below.shift(1, fill_value=False).astype(bool) & (f[f"ema9_{tf}"] < f[f"ema21_{tf}"])
    return long_, short_


def supertrend_flip(tf: str = "15m", min_adx: float = 20) -> tuple[Signal, Signal]:
    def long_(f):
        d = f[f"st_dir_{tf}"]
        return (d > 0) & (d.shift(1) < 0) & (f[f"adx_{tf}"] > min_adx)

    def short_(f):
        d = f[f"st_dir_{tf}"]
        return (d < 0) & (d.shift(1) > 0) & (f[f"adx_{tf}"] > min_adx)
    return long_, short_


def opening_range_breakout(minutes: int = 15) -> tuple[Signal, Signal]:
    def long_(f):
        return first_in_day(f["close"] > f[f"or{minutes}_hi"])

    def short_(f):
        return first_in_day(f["close"] < f[f"or{minutes}_lo"])
    return long_, short_


def bollinger_squeeze(tf: str = "15m", lookback: int = 100, quantile: float = 0.2) -> tuple[Signal, Signal]:
    def squeeze(f):
        w = f[f"bb_width_{tf}"]
        # the width of the previous bars of this timeframe: sample at bar closes, rank, carry forward
        closes = w[at_close_of(f, int(tf[:-1]))] if tf.endswith("m") else w
        q = closes.rolling(lookback, min_periods=lookback // 2).quantile(quantile).shift(1)
        return (w <= q.reindex(f.index).ffill() * 1.15)

    def long_(f):
        return cross_up(f[f"close_{tf}"], f[f"bb_up_{tf}"]) & squeeze(f).shift(1, fill_value=False).astype(bool)

    def short_(f):
        return cross_down(f[f"close_{tf}"], f[f"bb_lo_{tf}"]) & squeeze(f).shift(1, fill_value=False).astype(bool)
    return long_, short_


def _intraday(name: str, pair: tuple[Signal, Signal], atr_col: str, desc: str, **kw) -> Rule:
    return Rule(name=name, style="intraday", long_when=pair[0], short_when=pair[1], atr_col=atr_col,
                description=desc, **kw)


def _swing(name: str, pair: tuple[Signal, Signal], desc: str, **kw) -> Rule:
    exits = Exits(stop_atr=1.0, target_r=2.0, trail_after_r=1.0, trail_atr=1.0, premium_stop=0.5,
                  hold_days=5, last_day_exit=time(15, 15))
    return Rule(name=name, style="swing", long_when=pair[0], short_when=pair[1], atr_col="atr14_d",
                window=(time(9, 15), time(9, 16)), exits=exits, delta=0.5, min_days_left=6.0, max_per_day=1,
                description=desc, **kw)


def starter_rules() -> list[Rule]:
    return [
        _intraday("rsi_reversal_5m", rsi_reversal(), "atr14_5m",
                  "RSI(14) on 5-minute bars crosses back above 35 (below 65) while the 15-minute EMA21 is above "
                  "(below) the EMA50"),
        _intraday("ema_cross_5m", ema_cross(), "atr14_5m",
                  "EMA9 crosses EMA21 on 5-minute bars, on the same side of VWAP"),
        _intraday("vwap_pullback", vwap_pullback(), "atr14_5m",
                  "After 30 minutes mostly above (below) VWAP, a bar touches VWAP and closes back on the trend side"),
        _intraday("supertrend_15m", supertrend_flip(), "atr14_15m",
                  "Supertrend(10, 3) on 15-minute bars turns up (down) with ADX above 20"),
        _intraday("orb_15m", opening_range_breakout(15), "atr14_5m",
                  "First close above (below) the 09:15-09:30 range, until 11:30",
                  window=(time(9, 30), time(11, 30)), max_per_day=1),
        _intraday("bb_squeeze_15m", bollinger_squeeze(), "atr14_15m",
                  "15-minute Bollinger width in its lowest fifth, then a close outside the band"),
        _swing("rsi_reversal_d", rsi_reversal(40, 60, "d", "d"),
               "Daily RSI crosses back above 40 (below 60) with the daily EMA21 above (below) the EMA50"),
        _swing("ema_cross_d", _daily_ema_cross(), "Daily EMA9 crosses EMA21"),
        _swing("supertrend_d", supertrend_flip("d", 20), "Daily Supertrend turns, ADX above 20"),
        _swing("bb_squeeze_d", _daily_squeeze(), "Daily Bollinger squeeze, then a close outside the band"),
    ]


def _daily_ema_cross() -> tuple[Signal, Signal]:
    def long_(f):
        return cross_up(f["ema9_d"], f["ema21_d"])

    def short_(f):
        return cross_down(f["ema9_d"], f["ema21_d"])
    return long_, short_


def _daily_squeeze() -> tuple[Signal, Signal]:
    def squeeze(f):
        w = f["bb_width_d"]
        daily = w.groupby(f.index.normalize()).first()
        q = daily.rolling(100, min_periods=50).quantile(0.2).shift(1)
        return w <= q.reindex(f.index.normalize()).to_numpy() * 1.15

    def long_(f):
        return cross_up(f["close_d"], f["bb_up_d"]) & pd.Series(np.asarray(squeeze(f)), index=f.index)

    def short_(f):
        return cross_down(f["close_d"], f["bb_lo_d"]) & pd.Series(np.asarray(squeeze(f)), index=f.index)
    return long_, short_
