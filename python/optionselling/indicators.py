"""Chart indicators on Nifty bars, computed without look-ahead, and lined up on the 1-minute grid.

Every function takes bars indexed by their start time (as the minute store keeps them) and returns values
known at the close of each bar. `align` puts a series from 5-minute, 15-minute or daily bars on the 1-minute
grid: a 5-minute bar that starts at 09:15 closes with the 1-minute bar that starts at 09:19, so its value is
shown from that 1-minute bar on, and a daily value from the next day's open. Decisions are taken at the close
of a 1-minute bar and filled at the next bar's open.

Indicators: SMA, EMA, RSI (Wilder), MACD, ATR (Wilder), Bollinger bands and width, Supertrend, ADX with
+DI/-DI, VWAP (see below), the previous day's high/low/close, floor pivots and CPR, the opening range, and
the day's gap. `feature_frame` builds the standard panel the rules and the models read.

VWAP: index bars carry no volume, so `vwap` is the session's running mean of the typical price (high + low +
close) / 3 with equal weight per minute. It is the same in backtests and live, which is what matters for a
rule; it is not the futures VWAP a chart platform shows.
"""
from __future__ import annotations

from datetime import time

import numpy as np
import pandas as pd

from .minute_store import resample

SESSION_OPEN = time(9, 15)


# ---- moving averages and oscillators ----------------------------------------------------------

def sma(x: pd.Series, n: int) -> pd.Series:
    return x.rolling(n, min_periods=n).mean()


def ema(x: pd.Series, n: int) -> pd.Series:
    return x.ewm(span=n, adjust=False, min_periods=n).mean()


def wilder(x: pd.Series, n: int) -> pd.Series:
    """Wilder's smoothing (an EMA with alpha 1/n), seeded with the mean of the first n values."""
    x = x.astype(float)
    out = np.full(len(x), np.nan)
    vals = x.to_numpy()
    valid = np.flatnonzero(~np.isnan(vals))
    if len(valid) < n:
        return pd.Series(out, index=x.index)
    start = valid[0]
    seed_end = start + n
    if seed_end > len(vals) or np.isnan(vals[start:seed_end]).any():
        return x.ewm(alpha=1.0 / n, adjust=False, min_periods=n).mean()
    out[seed_end - 1] = vals[start:seed_end].mean()
    a = 1.0 / n
    prev = out[seed_end - 1]
    for i in range(seed_end, len(vals)):
        v = vals[i]
        if not np.isnan(v):
            prev = prev + a * (v - prev)
        out[i] = prev
    return pd.Series(out, index=x.index)


def rsi(close: pd.Series, n: int = 14) -> pd.Series:
    diff = close.diff()
    gain = wilder(diff.clip(lower=0), n)
    loss = wilder((-diff).clip(lower=0), n)
    rs = gain / loss.replace(0, np.nan)
    out = 100 - 100 / (1 + rs)
    return out.where(loss != 0, 100.0).where(gain.notna())


def macd(close: pd.Series, fast: int = 12, slow: int = 26, signal: int = 9) -> pd.DataFrame:
    line = ema(close, fast) - ema(close, slow)
    sig = line.ewm(span=signal, adjust=False, min_periods=signal).mean()
    return pd.DataFrame({"macd": line, "macd_signal": sig, "macd_hist": line - sig})


# ---- range and trend --------------------------------------------------------------------------

def true_range(df: pd.DataFrame) -> pd.Series:
    prev = df["close"].shift(1)
    tr = pd.concat([df["high"] - df["low"], (df["high"] - prev).abs(), (df["low"] - prev).abs()], axis=1)
    return tr.max(axis=1)


def atr(df: pd.DataFrame, n: int = 14) -> pd.Series:
    return wilder(true_range(df), n)


def bollinger(close: pd.Series, n: int = 20, k: float = 2.0) -> pd.DataFrame:
    mid = sma(close, n)
    sd = close.rolling(n, min_periods=n).std(ddof=0)
    up, lo = mid + k * sd, mid - k * sd
    return pd.DataFrame({"bb_mid": mid, "bb_up": up, "bb_lo": lo, "bb_width": (up - lo) / mid,
                         "bb_pctb": (close - lo) / (up - lo)})


def supertrend(df: pd.DataFrame, n: int = 10, mult: float = 3.0) -> pd.DataFrame:
    """Supertrend line and direction (+1 up, -1 down), the usual final-band rules."""
    a = atr(df, n).to_numpy()
    hl2 = ((df["high"] + df["low"]) / 2).to_numpy()
    close = df["close"].to_numpy()
    upper = hl2 + mult * a
    lower = hl2 - mult * a
    fu, fl = np.full(len(df), np.nan), np.full(len(df), np.nan)
    line, direction = np.full(len(df), np.nan), np.zeros(len(df))
    for i in range(len(df)):
        if np.isnan(a[i]):
            continue
        if i == 0 or np.isnan(fu[i - 1]):
            fu[i], fl[i] = upper[i], lower[i]
            direction[i] = 1.0
            line[i] = fl[i]
            continue
        fu[i] = upper[i] if (upper[i] < fu[i - 1] or close[i - 1] > fu[i - 1]) else fu[i - 1]
        fl[i] = lower[i] if (lower[i] > fl[i - 1] or close[i - 1] < fl[i - 1]) else fl[i - 1]
        if direction[i - 1] > 0:
            direction[i] = -1.0 if close[i] < fl[i] else 1.0
        else:
            direction[i] = 1.0 if close[i] > fu[i] else -1.0
        line[i] = fl[i] if direction[i] > 0 else fu[i]
    direction[np.isnan(line)] = np.nan
    return pd.DataFrame({"st_line": line, "st_dir": direction}, index=df.index)


def adx(df: pd.DataFrame, n: int = 14) -> pd.DataFrame:
    up = df["high"].diff()
    down = -df["low"].diff()
    plus_dm = up.where((up > down) & (up > 0), 0.0)
    minus_dm = down.where((down > up) & (down > 0), 0.0)
    tr = wilder(true_range(df), n)
    plus_di = 100 * wilder(plus_dm, n) / tr
    minus_di = 100 * wilder(minus_dm, n) / tr
    dx = 100 * (plus_di - minus_di).abs() / (plus_di + minus_di).replace(0, np.nan)
    return pd.DataFrame({"plus_di": plus_di, "minus_di": minus_di, "adx": wilder(dx, n)})


# ---- session levels ---------------------------------------------------------------------------

def _day(index: pd.DatetimeIndex) -> pd.DatetimeIndex:
    return index.normalize()


def vwap(df: pd.DataFrame) -> pd.Series:
    """Session running mean of the typical price (no volume on index bars; see the module note)."""
    tp = (df["high"] + df["low"] + df["close"]) / 3
    day = _day(df.index)
    return tp.groupby(day).cumsum() / tp.groupby(day).cumcount().add(1)


def day_levels(df: pd.DataFrame) -> pd.DataFrame:
    """Per 1-minute bar: today's open, the running high and low, the previous day's high, low and close,
    floor pivots and CPR from the previous day, and the gap at the open."""
    day = _day(df.index)
    g = df.groupby(day)
    daily = pd.DataFrame({"o": g["open"].first(), "h": g["high"].max(), "l": g["low"].min(), "c": g["close"].last()})
    prev = daily.shift(1)
    p = (prev["h"] + prev["l"] + prev["c"]) / 3
    bc = (prev["h"] + prev["l"]) / 2
    tc = 2 * p - bc
    lv = pd.DataFrame({"pdh": prev["h"], "pdl": prev["l"], "pdc": prev["c"], "pivot": p,
                       "r1": 2 * p - prev["l"], "s1": 2 * p - prev["h"],
                       "r2": p + (prev["h"] - prev["l"]), "s2": p - (prev["h"] - prev["l"]),
                       "cpr_lo": np.minimum(bc, tc), "cpr_hi": np.maximum(bc, tc),
                       "day_open": daily["o"], "gap_pct": 100 * (daily["o"] / prev["c"] - 1)})
    out = lv.reindex(day)
    out.index = df.index
    out["day_high"] = g["high"].cummax().to_numpy()
    out["day_low"] = g["low"].cummin().to_numpy()
    return out


def opening_range(df: pd.DataFrame, minutes: int = 15) -> pd.DataFrame:
    """High and low of the first `minutes` of each session, shown once that range is complete."""
    day = _day(df.index)
    since = (df.index - (day + pd.Timedelta(hours=9, minutes=15))) / pd.Timedelta(minutes=1)
    inside = (since >= 0) & (since < minutes)
    hi = df["high"].where(inside).groupby(day).transform("max")
    lo = df["low"].where(inside).groupby(day).transform("min")
    ready = since >= minutes - 1                          # known at the close of the range's last bar
    return pd.DataFrame({f"or{minutes}_hi": hi.where(ready), f"or{minutes}_lo": lo.where(ready)})


# ---- putting timeframes together ----------------------------------------------------------------

def align(values: pd.Series | pd.DataFrame, grid: pd.DatetimeIndex, minutes: int) -> pd.Series | pd.DataFrame:
    """Values computed on `minutes` bars (labelled by start) shown on a 1-minute `grid` from the close of the
    bar they belong to. For daily values (minutes >= 375) each day's value appears from the next session."""
    if minutes >= 375:
        shifted = values.copy()
        days = pd.DatetimeIndex(values.index).normalize()
        shifted.index = days
        grid_days = grid.normalize()
        uniq = pd.DatetimeIndex(sorted(set(grid_days)))
        prior = shifted.reindex(uniq.union(days)).sort_index().ffill().shift(1).reindex(uniq)
        out = prior.reindex(grid_days)
        out.index = grid
        return out
    moved = values.copy()
    moved.index = pd.DatetimeIndex(values.index) + pd.Timedelta(minutes=minutes - 1)
    return moved.reindex(grid.union(moved.index)).sort_index().ffill().reindex(grid)


def indicator_set(bars: pd.DataFrame, suffix: str) -> pd.DataFrame:
    """The standard indicators on one timeframe's bars, columns ending in `suffix`."""
    c = bars["close"]
    parts = {
        "ema9": ema(c, 9), "ema21": ema(c, 21), "ema50": ema(c, 50), "sma20": sma(c, 20), "sma200": sma(c, 200),
        "rsi14": rsi(c, 14), "atr14": atr(bars, 14), "close": c,
    }
    frame = pd.DataFrame(parts)
    frame = frame.join(macd(c)).join(bollinger(c)).join(supertrend(bars)).join(adx(bars))
    frame.columns = [f"{col}_{suffix}" for col in frame.columns]
    return frame


def feature_frame(m1: pd.DataFrame, vix: pd.DataFrame | None = None,
                  timeframes: tuple[int, ...] = (5, 15), daily_bars: pd.DataFrame | None = None) -> pd.DataFrame:
    """The 1-minute panel rules and models read: 1-minute close, session levels, the indicator set on each
    timeframe in `timeframes` and on daily bars, the opening ranges, VWAP, and India VIX (as known)."""
    grid = m1.index
    out = pd.DataFrame(index=grid)
    out["open"], out["high"], out["low"], out["close"] = m1["open"], m1["high"], m1["low"], m1["close"]
    out = out.join(day_levels(m1)).join(opening_range(m1, 15)).join(opening_range(m1, 30))
    out["vwap"] = vwap(m1)
    out["rsi14_1m"] = rsi(m1["close"], 14)
    out["ema9_1m"] = ema(m1["close"], 9)
    out["ema21_1m"] = ema(m1["close"], 21)
    for tf in timeframes:
        bars = resample(m1, tf)
        out = out.join(align(indicator_set(bars, f"{tf}m"), grid, tf))
    if daily_bars is None:
        g = m1.groupby(m1.index.normalize())
        daily_bars = pd.DataFrame({"open": g["open"].first(), "high": g["high"].max(), "low": g["low"].min(),
                                   "close": g["close"].last()})
    out = out.join(align(indicator_set(daily_bars, "d"), grid, 375))
    if vix is not None and not vix.empty:
        step = int(round(pd.Series(vix.index).diff().dropna().dt.total_seconds().mode().iloc[0] / 60))
        out["vix"] = align(vix["close"], grid, step)
    minute = (grid - grid.normalize()) / pd.Timedelta(minutes=1) - (9 * 60 + 15)
    out["minute"] = minute.astype(int)
    return out
