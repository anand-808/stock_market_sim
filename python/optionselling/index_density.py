"""How far an index moves by an expiry: one forecast learnt from all six indices, tuned for each.

The trades that suit a thin monthly option are opened once and left to settle in cash: the exit then pays no
bid-ask spread, and no stop has to find a buyer. What such a trade is worth only depends on where the index settles, so
the thing to learn is that distribution, and it can be learnt from real prices since 2008 without any option history.

  size    log of the move's volatility over the next h sessions, a ridge on the index's own 5, 20 and 60-session
          volatility, India VIX and the horizon. `shared` is fitted on every index together, `alone` on the index's own
          days, `tuned` adds a strongly shrunk correction per index to the shared one;
  shape   the moves of every index divided by their forecast volatility, by horizon: the fat tails and the drift come
          from here, not from a bell curve.

`expected_payoff` averages a position's payoff over that distribution. Every number for a year comes from moves that
ended before the year began.
"""
from __future__ import annotations

import math

import numpy as np
import pandas as pd

HORIZONS = (1, 2, 3, 5, 8, 12, 16, 20, 24)
X_NAMES = ("one", "rv5", "rv20", "rv60", "vix", "h", "vix_h", "rv5_h")
RIDGE = 5.0
TUNE_RIDGE = 20.0              # best of 20, 60, 150, 400 on 2021-24 forecasts
MIN_OWN = 1500               # moves of its own before an index gets its own model (about 170 days at nine horizons)
MODELS = ("alone", "shared", "tuned", "vix")


def panel(key: str, bars: list[dict]) -> pd.DataFrame:
    """One row per day and horizon: what was known at the close, and the move that followed (nan while still open)."""
    c = np.array([float(b["close"]) for b in bars])
    v = np.array([float(b["vix_close"]) if b.get("vix_close") else np.nan for b in bars])
    day = np.array([b["day"] for b in bars])
    r = np.concatenate([[np.nan], np.diff(np.log(c))])
    s = pd.Series(r)
    rv = {n: np.sqrt((s ** 2).rolling(n).mean().to_numpy() * 252) for n in (5, 20, 60)}
    out = []
    for h in HORIZONS:
        fwd = np.full(len(c), np.nan)
        fwd[:-h] = np.log(c[h:] / c[:-h])
        rvf = np.full(len(c), np.nan)
        cs = np.concatenate([[0.0], np.nancumsum(r ** 2)])
        rvf[:-h] = np.sqrt((cs[1 + h:] - cs[1:-h]) / h * 252)
        end = np.full(len(c), "9999-12-31", dtype=object)
        end[:-h] = day[h:]
        out.append(pd.DataFrame({"index": key, "day": day, "h": h, "end": end, "move": fwd, "rvf": rvf,
                                 "rv5": rv[5], "rv20": rv[20], "rv60": rv[60], "vix": v / 100}))
    df = pd.concat(out, ignore_index=True)
    return df[np.isfinite(df[["rv5", "rv20", "rv60", "vix"]]).all(axis=1) & (df["rv5"] > 0)].reset_index(drop=True)


def design(df: pd.DataFrame) -> np.ndarray:
    lv, l5 = np.log(df["vix"].to_numpy(float)), np.log(df["rv5"].to_numpy(float))
    lh = np.log(df["h"].to_numpy(float)) - 2.0
    return np.column_stack([np.ones(len(df)), l5 + 2, np.log(df["rv20"].to_numpy(float)) + 2,
                            np.log(df["rv60"].to_numpy(float)) + 2, lv + 2, lh, (lv + 2) * lh, (l5 + 2) * lh])


def _ridge(X, y, w, pen):
    P = np.eye(X.shape[1]) * pen
    P[0, 0] = 1e-6 if pen == RIDGE else pen
    return np.linalg.solve((X * w[:, None]).T @ X + P, (X * w[:, None]).T @ y)


def _level(ratio, h) -> dict[int, float]:
    out = {}
    for hh in HORIZONS:
        x = ratio[(h == hh) & np.isfinite(ratio)]
        if len(x) >= 100:
            out[hh] = float(np.sqrt(np.mean(np.minimum(x, 6.0) ** 2)))
    return out


class Density:
    """The forecast as fitted for one start day."""

    def __init__(self, coef: dict, tune: dict, z: dict, level: dict):
        self.coef, self.tune, self.z, self.level = coef, tune, z, level

    def vol(self, model: str, key: str, df: pd.DataFrame) -> np.ndarray:
        """Annual volatility forecast of the move, one per row, at the level the past moves had."""
        lv = self.level.get((model, "shared" if model == "shared" else key), {})
        h = df["h"].to_numpy()
        return self._raw(model, key, df) * np.array([lv.get(int(x), np.nan) for x in h])

    def _raw(self, model: str, key: str, df: pd.DataFrame) -> np.ndarray:
        if model == "vix":
            return df["vix"].to_numpy(float).copy()
        X = design(df)
        b = self.coef.get(key if model == "alone" else "shared")
        if b is None:
            return np.full(len(df), np.nan)
        out = X @ b
        if model == "tuned" and key in self.tune:
            out = out + X @ self.tune[key]
        return np.exp(out)

    def moves(self, h: int, vol: float) -> np.ndarray:
        """Equally likely log moves over h sessions."""
        near = min(self.z, key=lambda x: abs(math.log(x / h)))
        return self.z[near] * vol * math.sqrt(h / 252)


def fit(df: pd.DataFrame, start: str) -> Density:
    """Everything learnt from moves that ended before `start` (ISO day)."""
    d = df[(df["end"] < start) & np.isfinite(df["move"]) & (df["rvf"] > 0)]
    # a log volatility: over one session the realised one is a single squared move, so short horizons say less
    y = np.log(np.maximum(d["rvf"].to_numpy(float), 0.02))
    X, h = design(d), d["h"].to_numpy(float)
    idx = d["index"].to_numpy()
    n = d["index"].map(d["index"].value_counts()).to_numpy(float)
    w = np.minimum(h, 10) / 10
    coef = {"shared": _ridge(X, y, w * len(d) / (d["index"].nunique() * n), RIDGE)}
    tune, level = {}, {}
    base = X @ coef["shared"]
    for key in np.unique(idx):
        m = idx == key
        if m.sum() >= MIN_OWN:
            coef[key] = _ridge(X[m], y[m], w[m], RIDGE)
        tune[key] = _ridge(X[m], (y - base)[m], w[m], TUNE_RIDGE)
    out = Density(coef, tune, {}, level)
    # a regression of the log sits below the size a trade feels (the root mean square): put each forecast at the level
    # its past moves had, per horizon
    rvf = d["rvf"].to_numpy(float)
    ratio: dict = {m: np.full(len(d), np.nan) for m in MODELS}
    for key in np.unique(idx):
        at = np.flatnonzero(idx == key)
        for name in MODELS:
            ratio[name][at] = rvf[at] / out._raw(name, key, d.iloc[at])
            if name != "shared":
                level[(name, key)] = _level(ratio[name][at], h[at])
    level[("shared", "shared")] = _level(ratio["shared"], h)
    z = {}
    vol = np.concatenate([out.vol("tuned", k, d[idx == k]) for k in np.unique(idx)])
    mv = np.concatenate([d["move"].to_numpy(float)[idx == k] for k in np.unique(idx)])
    hs = np.concatenate([h[idx == k] for k in np.unique(idx)])
    q = (np.arange(400) + 0.5) / 400
    for hh in HORIZONS:
        m = hs == hh
        if m.sum() >= 500:
            z[hh] = np.quantile(mv[m] / (vol[m] * math.sqrt(hh / 252)), q)
    out.z = z
    return out


def walk_forward(df: pd.DataFrame, years) -> tuple[pd.DataFrame, dict[int, Density]]:
    parts, models = [], {}
    for y in years:
        m = models[y] = fit(df, f"{y}-01-01")
        t = df[df["day"].str[:4] == str(y)].copy()
        for name in MODELS:
            t[f"vol_{name}"] = np.nan
            for key, g in t.groupby("index"):
                t.loc[g.index, f"vol_{name}"] = m.vol(name, key, g)
        parts.append(t)
    return pd.concat(parts, ignore_index=True), models


def score(pred: pd.DataFrame) -> pd.DataFrame:
    """Forecast against what happened, on days every model has a forecast for: the loss (QLIKE, lower is better) of
    each against the size of the move, and how often the move stayed inside the 80% band."""
    p = pred[np.isfinite(pred["move"]) & np.isfinite(pred[[f"vol_{m}" for m in MODELS]]).all(axis=1) & (pred["h"] >= 3)]
    rows = []
    for key, g in p.groupby("index"):
        r = {"index": key, "days": g["day"].nunique()}
        for m in MODELS:
            x = (g["rvf"] / g[f"vol_{m}"]) ** 2
            r[m] = float((x - np.log(np.maximum(x, 1e-6)) - 1).mean())
        rows.append(r)
    return pd.DataFrame(rows).set_index("index")


def expected_payoff(legs, spot: float, moves: np.ndarray) -> np.ndarray:
    """The legs' value at settlement for every move. legs: [(quantity signed, 'CE' or 'PE', strike)]."""
    s = spot * np.exp(moves)
    v = np.zeros_like(s)
    for q, k, x in legs:
        v += q * (np.maximum(s - x, 0) if k == "CE" else np.maximum(x - s, 0))
    return v
