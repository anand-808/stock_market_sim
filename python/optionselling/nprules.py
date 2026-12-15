"""The starter rules' signals in numpy only, for the server's paper loop.

Same signals as `rules.starter_rules()` (which the backtests use) computed from the numpy panel
(`npcore.feature_panel`); `tests/test_nprules.py` checks they are identical, bar for bar, on the same bars.
Each entry of SIGNALS takes (panel, bars) and returns (long, short) boolean arrays on the 1-minute grid.
"""
from __future__ import annotations

import warnings
from typing import Callable

import numpy as np

from .npcore import Bars, ffill

Panel = dict[str, np.ndarray]


def _prev(a: np.ndarray, fill=np.nan) -> np.ndarray:
    a = np.asarray(a)
    out = np.empty_like(a, dtype=float if fill is np.nan else a.dtype)
    if len(a):
        out[0] = fill
        out[1:] = a[:-1]
    return out


def cross_up(a: np.ndarray, b) -> np.ndarray:
    b_prev = _prev(b) if isinstance(b, np.ndarray) else b
    with np.errstate(invalid="ignore"):
        return (a > b) & (_prev(a) <= b_prev)


def cross_down(a: np.ndarray, b) -> np.ndarray:
    b_prev = _prev(b) if isinstance(b, np.ndarray) else b
    with np.errstate(invalid="ignore"):
        return (a < b) & (_prev(a) >= b_prev)


def first_in_day(cond: np.ndarray, bars: Bars) -> np.ndarray:
    c = cond.astype(np.int64)
    cs = np.cumsum(c)
    starts = np.searchsorted(bars.day_id, bars.day_id, side="left")
    before = np.where(starts > 0, cs[np.maximum(starts - 1, 0)], 0)
    return cond & ((cs - before) == 1)


def _rolling_mean(x: np.ndarray, n: int) -> np.ndarray:
    out = np.full(len(x), np.nan)
    if len(x) >= n:
        out[n - 1:] = np.lib.stride_tricks.sliding_window_view(x, n).mean(axis=1)
    return out


def _rolling_quantile(x: np.ndarray, n: int, min_periods: int, q: float) -> np.ndarray:
    """pandas rolling(n, min_periods).quantile(q) (linear), missing values not counted."""
    out = np.full(len(x), np.nan)
    if not len(x):
        return out
    pad = np.r_[np.full(n - 1, np.nan), x]
    win = np.lib.stride_tricks.sliding_window_view(pad, n)
    cnt = (~np.isnan(win)).sum(axis=1)
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", RuntimeWarning)
        val = np.nanquantile(win, q, axis=1)
    return np.where(cnt >= min_periods, val, np.nan)


def _gt(a, b) -> np.ndarray:
    with np.errstate(invalid="ignore"):
        return np.asarray(a > b)


def _lt(a, b) -> np.ndarray:
    with np.errstate(invalid="ignore"):
        return np.asarray(a < b)


# ---- the rules --------------------------------------------------------------------------------------

def rsi_reversal(lo: float = 35, hi: float = 65, tf: str = "5m", trend_tf: str = "15m"):
    def sig(p: Panel, b: Bars):
        trend_up = _gt(p[f"ema21_{trend_tf}"], p[f"ema50_{trend_tf}"])
        trend_dn = _lt(p[f"ema21_{trend_tf}"], p[f"ema50_{trend_tf}"])
        return cross_up(p[f"rsi14_{tf}"], lo) & trend_up, cross_down(p[f"rsi14_{tf}"], hi) & trend_dn
    return sig


def ema_cross(tf: str = "5m"):
    def sig(p: Panel, b: Bars):
        return (cross_up(p[f"ema9_{tf}"], p[f"ema21_{tf}"]) & _gt(p["close"], p["vwap"]),
                cross_down(p[f"ema9_{tf}"], p[f"ema21_{tf}"]) & _lt(p["close"], p["vwap"]))
    return sig


def vwap_pullback(tf: str = "5m"):
    def sig(p: Panel, b: Bars):
        above = _gt(_rolling_mean(_gt(p["close"], p["vwap"]).astype(float), 30), 0.8)
        below = _gt(_rolling_mean(_lt(p["close"], p["vwap"]).astype(float), 30), 0.8)
        touch_up = (p["low"] <= p["vwap"]) & _gt(p["close"], p["vwap"])
        touch_dn = (p["high"] >= p["vwap"]) & _lt(p["close"], p["vwap"])
        long_ = touch_up & _prev(above, False).astype(bool) & _gt(p[f"ema9_{tf}"], p[f"ema21_{tf}"])
        short_ = touch_dn & _prev(below, False).astype(bool) & _lt(p[f"ema9_{tf}"], p[f"ema21_{tf}"])
        return long_, short_
    return sig


def supertrend_flip(tf: str = "15m", min_adx: float = 20):
    def sig(p: Panel, b: Bars):
        d = p[f"st_dir_{tf}"]
        strong = _gt(p[f"adx_{tf}"], min_adx)
        return (_gt(d, 0) & _lt(_prev(d), 0) & strong, _lt(d, 0) & _gt(_prev(d), 0) & strong)
    return sig


def opening_range_breakout(minutes: int = 15):
    def sig(p: Panel, b: Bars):
        return (first_in_day(_gt(p["close"], p[f"or{minutes}_hi"]), b),
                first_in_day(_lt(p["close"], p[f"or{minutes}_lo"]), b))
    return sig


def bollinger_squeeze(tf: str = "15m", lookback: int = 100, quantile: float = 0.2):
    m = int(tf[:-1])

    def squeeze(p: Panel) -> np.ndarray:
        w = p[f"bb_width_{tf}"]
        at = np.flatnonzero((p["minute"] % m) == (m - 1))
        q_s = _rolling_quantile(w[at], lookback, lookback // 2, quantile)
        q_s = np.r_[np.nan, q_s[:-1]] if len(q_s) else q_s            # shift(1) on the sampled closes
        q = np.full(len(w), np.nan)
        q[at] = q_s
        q = ffill(q)
        with np.errstate(invalid="ignore"):
            return w <= q * 1.15

    def sig(p: Panel, b: Bars):
        sq = _prev(squeeze(p), False).astype(bool)
        return (cross_up(p[f"close_{tf}"], p[f"bb_up_{tf}"]) & sq, cross_down(p[f"close_{tf}"], p[f"bb_lo_{tf}"]) & sq)
    return sig


def daily_ema_cross():
    def sig(p: Panel, b: Bars):
        return cross_up(p["ema9_d"], p["ema21_d"]), cross_down(p["ema9_d"], p["ema21_d"])
    return sig


def daily_squeeze():
    def squeeze(p: Panel, b: Bars) -> np.ndarray:
        w = p["bb_width_d"]
        n_days = int(b.day_id.max()) + 1 if len(b) else 0
        first = np.full(n_days, np.nan)
        for d in range(n_days):                                   # groupby(day).first(): first not NaN
            seg = w[b.day_id == d]
            ok = seg[~np.isnan(seg)]
            if len(ok):
                first[d] = ok[0]
        q = _rolling_quantile(first, 100, 50, 0.2)
        q = np.r_[np.nan, q[:-1]] if len(q) else q
        with np.errstate(invalid="ignore"):
            return w <= q[b.day_id] * 1.15

    def sig(p: Panel, b: Bars):
        sq = squeeze(p, b)
        return cross_up(p["close_d"], p["bb_up_d"]) & sq, cross_down(p["close_d"], p["bb_lo_d"]) & sq
    return sig


SIGNALS: dict[str, Callable[[Panel, Bars], tuple[np.ndarray, np.ndarray]]] = {
    "rsi_reversal_5m": rsi_reversal(),
    "ema_cross_5m": ema_cross(),
    "vwap_pullback": vwap_pullback(),
    "supertrend_15m": supertrend_flip(),
    "orb_15m": opening_range_breakout(15),
    "bb_squeeze_15m": bollinger_squeeze(),
    "rsi_reversal_d": rsi_reversal(40, 60, "d", "d"),
    "ema_cross_d": daily_ema_cross(),
    "supertrend_d": supertrend_flip("d", 20),
    "bb_squeeze_d": daily_squeeze(),
}
