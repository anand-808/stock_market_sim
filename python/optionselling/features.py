"""Model inputs and labels: what the ML and DL models see at a decision bar, and what they learn to predict.

Inputs (`model_inputs`): about 60 numbers per decision bar, all scale-free so a model trained on 2016 prices
works on 2026 prices: returns over the last minutes, distances to VWAP, moving averages, the day's levels and
the opening range measured in ATRs, the oscillators (RSI, MACD, ADX, Bollinger %B and width, Supertrend
direction) on 1/5/15-minute and daily bars, ATR and India VIX, time of day, day of week and trading days to
expiry. `sequence_inputs` adds the last 60 one-minute bars (returns and ranges in ATRs) for the DL models.

Labels (`barrier_labels`): from the open after each decision bar, does Nifty reach the target (entry plus
`up` ATRs) before the stop (entry minus `down` ATRs), before the time limit? One label for a long and one for
a short (mirror barriers), plus the move at the time limit in ATRs. These match the rules' exits (stop 1 ATR,
target 2 ATRs) so a model's "probability the target comes first" is the chance a trade works on Nifty;
whether it pays after option decay and costs is left to the backtester.
"""
from __future__ import annotations

from datetime import time

import numpy as np
import pandas as pd

DECISION_EVERY = 5                 # minutes between decision bars
FIRST_DECISION = time(9, 30)
LAST_DECISION = time(14, 30)
TIME_LIMIT = time(15, 15)


def decision_mask(f: pd.DataFrame, every: int = DECISION_EVERY, first: time = FIRST_DECISION,
                  last: time = LAST_DECISION) -> np.ndarray:
    """Bars whose close is a decision time: every `every` minutes from `first` to `last`."""
    m = f["minute"].to_numpy()
    lo = first.hour * 60 + first.minute - 555 - 1
    hi = last.hour * 60 + last.minute - 555 - 1
    return (m >= lo) & (m <= hi) & ((m + 1) % every == 0)


def model_inputs(f: pd.DataFrame, days_left: np.ndarray | None = None) -> pd.DataFrame:
    """The scale-free inputs for every row of the indicator panel `f`."""
    c = f["close"]
    a5 = f["atr14_5m"].replace(0, np.nan)
    a15 = f["atr14_15m"].replace(0, np.nan)
    ad = f["atr14_d"].replace(0, np.nan)
    day = f.index.normalize()
    x = pd.DataFrame(index=f.index)
    logc = np.log(c)
    for k in (1, 5, 15, 30, 60):
        x[f"ret_{k}m"] = (logc - logc.groupby(day).shift(k)) / (a5 / c)
    x["ret_open"] = (c - f["day_open"]) / a5
    x["gap"] = f["gap_pct"]
    x["ret_prev_close"] = (c - f["pdc"]) / ad
    for col, atr_ in (("vwap", a5), ("ema9_5m", a5), ("ema21_5m", a5), ("ema50_5m", a5), ("sma200_5m", a5),
                      ("ema9_15m", a15), ("ema21_15m", a15), ("ema50_15m", a15), ("bb_mid_5m", a5),
                      ("st_line_5m", a5), ("st_line_15m", a15), ("or15_hi", a5), ("or15_lo", a5),
                      ("or30_hi", a5), ("or30_lo", a5), ("pdh", ad), ("pdl", ad), ("pivot", ad), ("r1", ad),
                      ("s1", ad), ("cpr_lo", ad), ("cpr_hi", ad), ("day_high", a5), ("day_low", a5),
                      ("ema9_d", ad), ("ema21_d", ad), ("ema50_d", ad), ("sma200_d", ad)):
        x[f"to_{col}"] = (c - f[col]) / atr_
    for col in ("rsi14_1m", "rsi14_5m", "rsi14_15m", "rsi14_d", "bb_pctb_5m", "bb_pctb_15m", "bb_pctb_d",
                "bb_width_5m", "bb_width_15m", "bb_width_d", "adx_5m", "adx_15m", "adx_d", "st_dir_5m",
                "st_dir_15m", "st_dir_d", "vix"):
        if col in f:
            x[col] = f[col]
    x["macd_5m"] = f["macd_hist_5m"] / a5
    x["macd_15m"] = f["macd_hist_15m"] / a15
    x["macd_d"] = f["macd_hist_d"] / ad
    x["di_5m"] = f["plus_di_5m"] - f["minus_di_5m"]
    x["di_15m"] = f["plus_di_15m"] - f["minus_di_15m"]
    x["di_d"] = f["plus_di_d"] - f["minus_di_d"]
    x["atr_5m_pct"] = 100 * a5 / c
    x["atr_d_pct"] = 100 * ad / c
    x["day_range_atr"] = (f["day_high"] - f["day_low"]) / ad
    r1 = logc.groupby(day).diff()
    x["rv_30m"] = r1.groupby(day).transform(lambda s: s.rolling(30, min_periods=10).std()) * np.sqrt(375) * 100
    if "vix" in f:
        vix_prev = f["vix"].groupby(day).transform("first")
        x["vix_change"] = f["vix"] - vix_prev
    x["minute"] = f["minute"]
    x["weekday"] = f.index.weekday
    if days_left is not None:
        x["days_left"] = days_left
    return x.replace([np.inf, -np.inf], np.nan).astype("float32")


def sequence_inputs(f: pd.DataFrame, rows: np.ndarray, length: int = 60) -> np.ndarray:
    """For each row index in `rows`: the last `length` 1-minute bars as (return, high-close, close-low) in 5-minute
    ATRs, oldest first, zero-padded before the first bar of the data. Shape (len(rows), length, 3)."""
    c = f["close"].to_numpy(float)
    h = f["high"].to_numpy(float)
    lo = f["low"].to_numpy(float)
    a = f["atr14_5m"].to_numpy(float)
    prev = np.r_[c[0], c[:-1]]
    ret = c - prev
    feats = np.stack([ret, h - c, c - lo], axis=1)
    out = np.zeros((len(rows), length, 3), dtype=np.float32)
    for n, i in enumerate(rows):
        lo_i = max(0, i - length + 1)
        seg = feats[lo_i:i + 1] / (a[i] if np.isfinite(a[i]) and a[i] > 0 else 1.0)
        out[n, length - len(seg):] = seg
    return out


def barrier_labels(f: pd.DataFrame, rows: np.ndarray, atr_col: str = "atr14_5m", up: float = 2.0,
                   down: float = 1.0, limit: time = TIME_LIMIT) -> pd.DataFrame:
    """Triple-barrier outcome of a long and a short entered at the open after each decision row.

    long_win / short_win: 1 if the target came first, 0 if the stop came first or neither by the time limit
    (a bar touching both counts as the stop). move: Nifty's change from the entry to the time-limit bar's open
    (or the last bar of the day), in ATRs."""
    o = f["open"].to_numpy(float)
    h = f["high"].to_numpy(float)
    lo = f["low"].to_numpy(float)
    a = f[atr_col].to_numpy(float)
    minute = f["minute"].to_numpy()
    day = f.index.normalize()
    codes, _ = pd.factorize(day, sort=True)
    ends = np.searchsorted(codes, codes, side="right")
    lim = limit.hour * 60 + limit.minute - 555
    res = np.full((len(rows), 5), np.nan)
    for n, i in enumerate(rows):
        e = i + 1
        if e >= len(o) or codes[e] != codes[i] or not np.isfinite(a[i]) or a[i] <= 0:
            continue
        end = ends[i]
        stop_k = int(np.searchsorted(minute[e:end], lim, side="left")) + e
        stop_k = min(stop_k, end - 1)
        if stop_k <= e:
            continue
        px = o[e]
        hh, ll = h[e:stop_k], lo[e:stop_k]
        up_l, dn_l = px + up * a[i], px - down * a[i]
        long_t = _first(hh >= up_l)
        long_s = _first(ll <= dn_l)
        short_t = _first(ll <= px - up * a[i])
        short_s = _first(hh >= px + down * a[i])
        res[n, 0] = 1.0 if long_t < long_s else 0.0
        res[n, 1] = 1.0 if short_t < short_s else 0.0
        res[n, 2] = (o[stop_k] - px) / a[i]
        res[n, 3] = min(long_t, long_s)
        res[n, 4] = min(short_t, short_s)
    out = pd.DataFrame(res, columns=["long_win", "short_win", "move", "long_bars", "short_bars"],
                       index=f.index[rows])
    return out


def _first(hit: np.ndarray) -> float:
    k = np.flatnonzero(hit)
    return float(k[0]) if len(k) else np.inf
