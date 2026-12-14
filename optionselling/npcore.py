"""The indicator panel and model inputs in numpy only, for the server (1 GB, no pandas).

Same columns and the same rules as `indicators.feature_frame` and `features.model_inputs` (which the backtests
and the model training use); `tests/test_npcore.py` checks the two agree to 1e-9 on real minutes, so what the
algo reads live is what it was tested on.

Input: 1-minute bars as arrays (`Bars`): naive IST start times (datetime64[m]), open, high, low, close, and
optionally India VIX 5-minute bars. Output: dict column -> float64 array on the 1-minute grid.
"""
from __future__ import annotations

import hashlib
import threading
import warnings
from dataclasses import dataclass

import numpy as np

OPEN_MIN = 9 * 60 + 15


@dataclass
class Bars:
    ts: np.ndarray            # datetime64[m], bar start, naive IST, sorted
    o: np.ndarray
    h: np.ndarray
    l: np.ndarray
    c: np.ndarray

    def __post_init__(self):
        self.ts = np.asarray(self.ts, dtype="datetime64[m]")
        self.o, self.h, self.l, self.c = (np.asarray(a, dtype=float) for a in (self.o, self.h, self.l, self.c))
        day = self.ts.astype("datetime64[D]")
        self.day = day
        _, self.day_id = np.unique(day, return_inverse=True)
        self.minute = ((self.ts - day) / np.timedelta64(1, "m")).astype(int) - OPEN_MIN

    def __len__(self) -> int:
        return len(self.ts)


# ---- moving averages ---------------------------------------------------------------------------

def ema(x: np.ndarray, n: int) -> np.ndarray:
    """pandas ewm(span=n, adjust=False, min_periods=n).mean()."""
    return _ewm_alpha(np.asarray(x, dtype=float), 2.0 / (n + 1), n)


def sma(x: np.ndarray, n: int) -> np.ndarray:
    """pandas rolling(n, min_periods=n).mean()."""
    x = np.asarray(x, dtype=float)
    out = np.full(len(x), np.nan)
    if len(x) >= n:
        out[n - 1:] = np.lib.stride_tricks.sliding_window_view(x, n).mean(axis=1)
    return out


def rolling_std(x: np.ndarray, n: int) -> np.ndarray:
    """pandas rolling(n, min_periods=n).std(ddof=0)."""
    x = np.asarray(x, dtype=float)
    out = np.full(len(x), np.nan)
    if len(x) >= n:
        out[n - 1:] = np.lib.stride_tricks.sliding_window_view(x, n).std(axis=1)
    return out


def ffill(v: np.ndarray) -> np.ndarray:
    """NaN replaced by the last value before it that is not NaN (pandas ffill)."""
    v = np.asarray(v, dtype=float)
    idx = np.where(np.isnan(v), -1, np.arange(len(v)))
    np.maximum.accumulate(idx, out=idx)
    return np.where(idx >= 0, v[np.clip(idx, 0, None)], np.nan)


def wilder(x: np.ndarray, n: int) -> np.ndarray:
    """Wilder's smoothing seeded with the mean of the first n values (same as indicators.wilder)."""
    x = np.asarray(x, dtype=float)
    out = np.full(len(x), np.nan)
    valid = np.flatnonzero(~np.isnan(x))
    if len(valid) < n:
        return out
    start = valid[0]
    end = start + n
    if end > len(x) or np.isnan(x[start:end]).any():
        return _ewm_alpha(x, 1.0 / n, n)
    prev = float(x[start:end].mean())
    out[end - 1] = prev
    a = 1.0 / n
    vals = x[end:].tolist()                     # plain floats: the same IEEE arithmetic, far fewer objects
    res = [0.0] * len(vals)
    for k, v in enumerate(vals):
        if v == v:                              # not NaN
            prev = prev + a * (v - prev)
        res[k] = prev
    out[end:] = res
    return out


def _ewm_alpha(x: np.ndarray, alpha: float, min_periods: int) -> np.ndarray:
    """pandas ewm(alpha=alpha, adjust=False, min_periods=min_periods).mean() with ignore_na=False: a gap of
    missing values ages the old average, as pandas does."""
    out = np.full(len(x), np.nan)
    keep = 1.0 - alpha
    y = np.nan
    seen = 0
    old = 1.0
    for i, v in enumerate(x.tolist()):
        if v != v:                                  # NaN
            if seen:
                old *= keep
                if seen >= min_periods:
                    out[i] = y
            continue
        if seen == 0:
            y = v
        else:
            old *= keep
            if y != v:
                y = (old * y + alpha * v) / (old + alpha)
        old = 1.0
        seen += 1
        if seen >= min_periods:
            out[i] = y
    return out


def rsi(c: np.ndarray, n: int = 14) -> np.ndarray:
    diff = np.r_[np.nan, np.diff(c)]
    gain = wilder(np.where(np.isnan(diff), np.nan, np.maximum(diff, 0)), n)
    loss = wilder(np.where(np.isnan(diff), np.nan, np.maximum(-diff, 0)), n)
    with np.errstate(divide="ignore", invalid="ignore"):
        rs = gain / np.where(loss == 0, np.nan, loss)
        out = 100 - 100 / (1 + rs)
    out = np.where(loss == 0, 100.0, out)
    return np.where(np.isnan(gain), np.nan, out)


def macd(c: np.ndarray, fast: int = 12, slow: int = 26, signal: int = 9) -> dict:
    line = ema(c, fast) - ema(c, slow)
    sig = ema(line, signal)
    return {"macd": line, "macd_signal": sig, "macd_hist": line - sig}


def true_range(h: np.ndarray, l: np.ndarray, c: np.ndarray) -> np.ndarray:
    prev = np.r_[np.nan, c[:-1]]
    tr = np.nanmax(np.vstack([h - l, np.abs(h - prev), np.abs(l - prev)]), axis=0)
    return tr


def atr(h, l, c, n: int = 14) -> np.ndarray:
    return wilder(true_range(h, l, c), n)


def bollinger(c: np.ndarray, n: int = 20, k: float = 2.0) -> dict:
    mid = sma(c, n)
    sd = rolling_std(c, n)
    up, lo = mid + k * sd, mid - k * sd
    with np.errstate(divide="ignore", invalid="ignore"):
        return {"bb_mid": mid, "bb_up": up, "bb_lo": lo, "bb_width": (up - lo) / mid, "bb_pctb": (c - lo) / (up - lo)}


def supertrend(h, l, c, n: int = 10, mult: float = 3.0) -> dict:
    a = atr(h, l, c, n)
    hl2 = (h + l) / 2
    upper, lower = hl2 + mult * a, hl2 - mult * a
    N = len(c)
    nan = float("nan")
    av, up_l, lo_l, cl = a.tolist(), upper.tolist(), lower.tolist(), np.asarray(c, dtype=float).tolist()
    fu, fl, line, direction = [nan] * N, [nan] * N, [nan] * N, [0.0] * N   # plain floats, as above
    for i in range(N):
        if av[i] != av[i]:
            continue
        if i == 0 or fu[i - 1] != fu[i - 1]:
            fu[i], fl[i] = up_l[i], lo_l[i]
            direction[i] = 1.0
            line[i] = fl[i]
            continue
        fu[i] = up_l[i] if (up_l[i] < fu[i - 1] or cl[i - 1] > fu[i - 1]) else fu[i - 1]
        fl[i] = lo_l[i] if (lo_l[i] > fl[i - 1] or cl[i - 1] < fl[i - 1]) else fl[i - 1]
        if direction[i - 1] > 0:
            direction[i] = -1.0 if cl[i] < fl[i] else 1.0
        else:
            direction[i] = 1.0 if cl[i] > fu[i] else -1.0
        line[i] = fl[i] if direction[i] > 0 else fu[i]
    line_a, dir_a = np.array(line, dtype=float), np.array(direction, dtype=float)
    dir_a[np.isnan(line_a)] = np.nan
    return {"st_line": line_a, "st_dir": dir_a}


def adx(h, l, c, n: int = 14) -> dict:
    up = np.r_[np.nan, np.diff(h)]
    down = np.r_[np.nan, -np.diff(l)]
    with np.errstate(invalid="ignore"):
        plus_dm = np.where((up > down) & (up > 0), up, 0.0)
        minus_dm = np.where((down > up) & (down > 0), down, 0.0)
    tr = wilder(true_range(h, l, c), n)
    with np.errstate(divide="ignore", invalid="ignore"):
        plus_di = 100 * wilder(plus_dm, n) / tr
        minus_di = 100 * wilder(minus_dm, n) / tr
        s = plus_di + minus_di
        dx = 100 * np.abs(plus_di - minus_di) / np.where(s == 0, np.nan, s)
    return {"plus_di": plus_di, "minus_di": minus_di, "adx": wilder(dx, n)}


# ---- sessions and timeframes -------------------------------------------------------------------

def _day_bounds(day_id: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    k = np.arange(day_id.max() + 1) if len(day_id) else np.arange(0)
    return np.searchsorted(day_id, k, side="left"), np.searchsorted(day_id, k, side="right")


def vwap(b: Bars) -> np.ndarray:
    tp = (b.h + b.l + b.c) / 3
    starts, ends = _day_bounds(b.day_id)
    out = np.empty(len(b))
    for s, e in zip(starts, ends):
        out[s:e] = np.cumsum(tp[s:e]) / np.arange(1, e - s + 1)
    return out


def day_levels(b: Bars) -> dict:
    starts, ends = _day_bounds(b.day_id)
    o = b.o[starts]
    hi = np.array([b.h[s:e].max() for s, e in zip(starts, ends)])
    lo = np.array([b.l[s:e].min() for s, e in zip(starts, ends)])
    cl = b.c[ends - 1]
    ph, pl, pc = (np.r_[np.nan, a[:-1]] for a in (hi, lo, cl))
    p = (ph + pl + pc) / 3
    bc = (ph + pl) / 2
    tc = 2 * p - bc
    per_day = {"pdh": ph, "pdl": pl, "pdc": pc, "pivot": p, "r1": 2 * p - pl, "s1": 2 * p - ph,
               "r2": p + (ph - pl), "s2": p - (ph - pl), "cpr_lo": np.minimum(bc, tc), "cpr_hi": np.maximum(bc, tc),
               "day_open": o, "gap_pct": 100 * (o / pc - 1)}
    out = {k: v[b.day_id] for k, v in per_day.items()}
    dh, dl = np.empty(len(b)), np.empty(len(b))
    for s, e in zip(starts, ends):
        dh[s:e] = np.maximum.accumulate(b.h[s:e])
        dl[s:e] = np.minimum.accumulate(b.l[s:e])
    out["day_high"], out["day_low"] = dh, dl
    return out


def opening_range(b: Bars, minutes: int = 15) -> dict:
    starts, ends = _day_bounds(b.day_id)
    hi, lo = np.full(len(b), np.nan), np.full(len(b), np.nan)
    for s, e in zip(starts, ends):
        m = b.minute[s:e]
        inside = (m >= 0) & (m < minutes)
        if not inside.any():
            continue
        ready = m >= minutes - 1
        hi[s:e][ready] = b.h[s:e][inside].max()
        lo[s:e][ready] = b.l[s:e][inside].min()
    return {f"or{minutes}_hi": hi, f"or{minutes}_lo": lo}


@dataclass
class Resampled:
    o: np.ndarray
    h: np.ndarray
    l: np.ndarray
    c: np.ndarray
    label: np.ndarray        # datetime64[m] bar start
    shown_from: np.ndarray   # datetime64[m]: first 1-minute bar start at which the value is known


def resample(b: Bars, minutes: int) -> Resampled:
    """Bars of `minutes` anchored at 09:15 (minute_store.resample), labelled by their start."""
    bucket = b.minute // minutes                      # floor division, as minute_store.resample
    key = b.day_id.astype(np.int64) * 100_000 + bucket
    change = np.r_[True, key[1:] != key[:-1]]
    first = np.flatnonzero(change)
    last = np.r_[first[1:] - 1, len(b) - 1]
    o = b.o[first]
    c = b.c[last]
    h = np.maximum.reduceat(b.h, first)
    l = np.minimum.reduceat(b.l, first)
    label = b.day[first] + np.timedelta64(OPEN_MIN, "m") + (bucket[first] * minutes).astype("timedelta64[m]")
    return Resampled(o, h, l, c, label, label + np.timedelta64(minutes - 1, "m"))


def day_bars(b: Bars) -> Resampled:
    starts, ends = _day_bounds(b.day_id)
    o = b.o[starts]
    c = b.c[ends - 1]
    h = np.maximum.reduceat(b.h, starts)
    l = np.minimum.reduceat(b.l, starts)
    label = b.day[starts].astype("datetime64[m]")
    return Resampled(o, h, l, c, label, label)


def align(values: np.ndarray, shown_from: np.ndarray, grid: np.ndarray) -> np.ndarray:
    """Each grid minute gets the last value (not NaN) whose `shown_from` is at or before it, as
    indicators.align (reindex on the union, then forward fill)."""
    idx = np.searchsorted(shown_from, grid, side="right") - 1
    vals = ffill(values)
    return np.where(idx >= 0, vals[np.clip(idx, 0, None)], np.nan)


def align_daily(values: np.ndarray, day_labels: np.ndarray, b: Bars) -> np.ndarray:
    """A daily value shown from the next session on: the last value (not NaN) of a day before this one."""
    days = day_labels.astype("datetime64[D]")
    pos = np.searchsorted(days, b.day, side="left") - 1          # last day strictly before
    vals = ffill(values)
    return np.where(pos >= 0, vals[np.clip(pos, 0, None)], np.nan)


def daily_bars(days, o, h, l, c) -> Resampled:
    """Day bars from another source (a longer daily history), for `feature_panel(daily=...)`."""
    label = np.asarray(days, dtype="datetime64[D]").astype("datetime64[m]")
    arr = [np.asarray(a, dtype=float) for a in (o, h, l, c)]
    return Resampled(*arr, label, label)


def indicator_set(r: Resampled, suffix: str) -> dict:
    c = r.c
    out = {"ema9": ema(c, 9), "ema21": ema(c, 21), "ema50": ema(c, 50), "sma20": sma(c, 20), "sma200": sma(c, 200),
           "rsi14": rsi(c, 14), "atr14": atr(r.h, r.l, c, 14), "close": c}
    out.update(macd(c))
    out.update(bollinger(c))
    out.update(supertrend(r.h, r.l, c))
    out.update(adx(r.h, r.l, c))
    return {f"{k}_{suffix}": v for k, v in out.items()}


_SHARED: list = [None, None]       # (key, panel) of the last shared_feature_panel call
_SHARED_LOCK = threading.Lock()


def _fingerprint(*arrays) -> bytes:
    h = hashlib.blake2b(digest_size=16)
    for a in arrays:
        if a is None:
            h.update(b"-")
            continue
        a = np.ascontiguousarray(a)
        h.update(str((a.dtype.str, a.shape)).encode())
        h.update(a.view(np.uint8).ravel() if a.size else b"")
    return h.digest()


def shared_feature_panel(b: Bars, vix: Bars | None = None, daily: Resampled | None = None) -> dict[str, np.ndarray]:
    """feature_panel, computed once for the same bars: the paper book and the profile simulators read the same
    minute, so the second call takes the first one's panel. Callers must not write into the arrays."""
    parts = [b.ts, b.o, b.h, b.l, b.c]
    if vix is not None:
        parts += [vix.ts, vix.o, vix.h, vix.l, vix.c]
    else:
        parts.append(None)
    if daily is not None:
        parts += [daily.o, daily.h, daily.l, daily.c, daily.label, daily.shown_from]
    else:
        parts.append(None)
    key = _fingerprint(*parts)
    with _SHARED_LOCK:
        if _SHARED[0] == key:
            return _SHARED[1]
    panel = feature_panel(b, vix, daily=daily)
    with _SHARED_LOCK:
        _SHARED[0], _SHARED[1] = key, panel
    return panel


def feature_panel(b: Bars, vix: Bars | None = None, timeframes: tuple[int, ...] = (5, 15),
                  daily: Resampled | None = None) -> dict[str, np.ndarray]:
    """The same columns as indicators.feature_frame (`daily` as its `daily_bars`)."""
    p: dict[str, np.ndarray] = {"open": b.o, "high": b.h, "low": b.l, "close": b.c}
    p.update(day_levels(b))
    p.update(opening_range(b, 15))
    p.update(opening_range(b, 30))
    p["vwap"] = vwap(b)
    p["rsi14_1m"] = rsi(b.c, 14)
    p["ema9_1m"] = ema(b.c, 9)
    p["ema21_1m"] = ema(b.c, 21)
    for tf in timeframes:
        r = resample(b, tf)
        for k, v in indicator_set(r, f"{tf}m").items():
            p[k] = align(v, r.shown_from, b.ts)
    d = daily if daily is not None else day_bars(b)
    for k, v in indicator_set(d, "d").items():
        p[k] = align_daily(v, d.label, b)
    if vix is not None and len(vix) > 1:
        steps, counts = np.unique(np.diff(vix.ts).astype(np.int64), return_counts=True)
        step = int(steps[np.argmax(counts)])                       # the mode, as feature_frame
        p["vix"] = align(vix.c, vix.ts + np.timedelta64(step - 1, "m"), b.ts)
    p["minute"] = b.minute.astype(float)
    return p


# ---- model inputs ---------------------------------------------------------------------------------

def _rolling_std_by_day(r: np.ndarray, starts, ends, n: int, min_periods: int) -> np.ndarray:
    """pandas groupby(day).rolling(n, min_periods).std() (ddof 1, missing values not counted)."""
    out = np.full(len(r), np.nan)
    for s, e in zip(starts, ends):
        seg = np.r_[np.full(n - 1, np.nan), r[s:e]]
        win = np.lib.stride_tricks.sliding_window_view(seg, n)
        cnt = (~np.isnan(win)).sum(axis=1)
        with warnings.catch_warnings():
            warnings.simplefilter("ignore", RuntimeWarning)          # all-missing windows give NaN
            sd = np.nanstd(win, axis=1, ddof=1)
        out[s:e] = np.where(cnt >= min_periods, sd, np.nan)
    return out


def _first_valid_by_day(v: np.ndarray, starts, ends) -> np.ndarray:
    """pandas groupby(day).transform("first"): the day's first value that is not NaN."""
    out = np.full(len(starts), np.nan)
    for k, (s, e) in enumerate(zip(starts, ends)):
        ok = np.flatnonzero(~np.isnan(v[s:e]))
        if len(ok):
            out[k] = v[s + ok[0]]
    return out

def model_inputs(p: dict[str, np.ndarray], b: Bars, days_left: np.ndarray | None = None) -> dict[str, np.ndarray]:
    """The same columns as features.model_inputs (float32)."""
    c = p["close"]
    with np.errstate(divide="ignore", invalid="ignore"):
        a5 = np.where(p["atr14_5m"] == 0, np.nan, p["atr14_5m"])
        a15 = np.where(p["atr14_15m"] == 0, np.nan, p["atr14_15m"])
        ad = np.where(p["atr14_d"] == 0, np.nan, p["atr14_d"])
        x: dict[str, np.ndarray] = {}
        logc = np.log(c)
        starts, ends = _day_bounds(b.day_id)
        pos_in_day = np.arange(len(b)) - starts[b.day_id]
        for k in (1, 5, 15, 30, 60):
            prev = np.r_[np.full(k, np.nan), logc[:-k]] if len(logc) > k else np.full(len(logc), np.nan)
            prev = np.where(pos_in_day >= k, prev, np.nan)
            x[f"ret_{k}m"] = (logc - prev) / (a5 / c)
        x["ret_open"] = (c - p["day_open"]) / a5
        x["gap"] = p["gap_pct"]
        x["ret_prev_close"] = (c - p["pdc"]) / ad
        for col, atr_ in (("vwap", a5), ("ema9_5m", a5), ("ema21_5m", a5), ("ema50_5m", a5), ("sma200_5m", a5),
                          ("ema9_15m", a15), ("ema21_15m", a15), ("ema50_15m", a15), ("bb_mid_5m", a5),
                          ("st_line_5m", a5), ("st_line_15m", a15), ("or15_hi", a5), ("or15_lo", a5),
                          ("or30_hi", a5), ("or30_lo", a5), ("pdh", ad), ("pdl", ad), ("pivot", ad), ("r1", ad),
                          ("s1", ad), ("cpr_lo", ad), ("cpr_hi", ad), ("day_high", a5), ("day_low", a5),
                          ("ema9_d", ad), ("ema21_d", ad), ("ema50_d", ad), ("sma200_d", ad)):
            x[f"to_{col}"] = (c - p[col]) / atr_
        for col in ("rsi14_1m", "rsi14_5m", "rsi14_15m", "rsi14_d", "bb_pctb_5m", "bb_pctb_15m", "bb_pctb_d",
                    "bb_width_5m", "bb_width_15m", "bb_width_d", "adx_5m", "adx_15m", "adx_d", "st_dir_5m",
                    "st_dir_15m", "st_dir_d", "vix"):
            if col in p:
                x[col] = p[col]
        x["macd_5m"] = p["macd_hist_5m"] / a5
        x["macd_15m"] = p["macd_hist_15m"] / a15
        x["macd_d"] = p["macd_hist_d"] / ad
        x["di_5m"] = p["plus_di_5m"] - p["minus_di_5m"]
        x["di_15m"] = p["plus_di_15m"] - p["minus_di_15m"]
        x["di_d"] = p["plus_di_d"] - p["minus_di_d"]
        x["atr_5m_pct"] = 100 * a5 / c
        x["atr_d_pct"] = 100 * ad / c
        x["day_range_atr"] = (p["day_high"] - p["day_low"]) / ad
        r1 = np.r_[np.nan, np.diff(logc)]
        r1 = np.where(pos_in_day >= 1, r1, np.nan)
        x["rv_30m"] = _rolling_std_by_day(r1, starts, ends, 30, 10) * np.sqrt(375) * 100
        if "vix" in p:
            x["vix_change"] = p["vix"] - _first_valid_by_day(p["vix"], starts, ends)[b.day_id]
        x["minute"] = p["minute"]
        wd = ((b.day.astype("datetime64[D]").astype(np.int64) + 3) % 7).astype(float)   # 1970-01-01 was a Thursday
        x["weekday"] = wd
        if days_left is not None:
            x["days_left"] = np.asarray(days_left, dtype=float)
    return {k: np.where(np.isfinite(v), v, np.nan).astype(np.float32) for k, v in x.items()}
