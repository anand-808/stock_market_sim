"""Results nights: does an index move more overnight when a heavyweight reports after the close?

`load` gives each session the share of the index's weight that reports before the next open. `study` compares nights
with a heavy load against ordinary nights of the same length (a weekend against weekends), in units of the day's own
expected move (India VIX), so a wild market does not pass for a results effect. `rule` is the size cut the study
supports. It only ever cuts risk: it never opens or enlarges a trade.

Dates: trained/stocks/results_dates.csv. HDFC Bank, ICICI Bank and Infosys go back to 2015 (from their US-listed
shares; some dates before 2018 are the US filing's, a day or more late, so the study starts in 2018). Reliance and
Axis Bank only from 2024. Live, the desk's results calendar supplies them.
"""
from __future__ import annotations

import math
from pathlib import Path

import numpy as np
import pandas as pd

HERE = Path(__file__).resolve().parent / "trained" / "stocks"
FIRST = "2018-01-01"


def dates(path: Path | None = None) -> pd.DataFrame:
    return pd.read_csv(path or HERE / "results_dates.csv", parse_dates=["day"])


def load(weights: pd.DataFrame, results: pd.DataFrame) -> pd.Series:
    """The share of index weight that reports after each session's close and before the next open. Results on a day
    the market is shut belong to the night that spans it."""
    out = pd.Series(0.0, index=weights.index)
    for sym, day in zip(results["symbol"], results["day"]):
        at = weights.index.searchsorted(day, side="right") - 1
        if at < 0 or sym not in weights or day > weights.index[-1] + pd.Timedelta(days=5):
            continue
        w = weights[sym].iloc[at]
        if np.isfinite(w):
            out.iloc[at] += w
    return out


def nights(index: pd.DataFrame, vix: pd.Series) -> pd.DataFrame:
    """Every night of an index in units of its expected daily move from the VIX: the gap, and the next session's
    farthest price from tonight's close."""
    v = vix.reindex(index.index).ffill(limit=3)
    day = v / 100 / math.sqrt(252)
    lc = np.log(index["close"])
    # an index can run wilder or calmer than Nifty's VIX says: scale by its own past ratio
    real = lc.diff().rolling(250, min_periods=60).std() / day.rolling(250, min_periods=60).mean()
    unit = day * real
    d = pd.DataFrame({"gap": (np.log(index["open"].shift(-1)) - lc) / unit,
                      "far": np.maximum(np.log(index["high"].shift(-1)) - lc, lc - np.log(index["low"].shift(-1))) / unit,
                      "next": (lc.shift(-1) - lc) / unit})
    d["days_shut"] = pd.Series(index.index, index=index.index).shift(-1).sub(pd.Series(index.index, index=index.index)).dt.days
    d["abs_gap"], d["abs_next"] = d["gap"].abs(), d["next"].abs()
    return d


def study(n: pd.DataFrame, ld: pd.Series, threshold: float, first: str = FIRST, last: str = "2026-12-31",
          runs: int = 5000, seed: int = 3) -> dict:
    """Heavy nights against ordinary ones, matched on weekend or not: the ratio of average moves, how often ordinary
    nights drawn at random match it, and the share of nights past two expected moves."""
    d = n.assign(load=ld.reindex(n.index)).loc[first:last].dropna(subset=["abs_gap", "far"])
    heavy = d["load"] >= threshold
    long = d["days_shut"] > 1
    rng = np.random.default_rng(seed)
    out = {"threshold": threshold, "heavy_nights": int(heavy.sum()), "weekend_share": float(long[heavy].mean())}
    if heavy.sum() < 8:
        return out
    pools = {w: d[(~heavy) & (d["load"] == 0) & (long == w)] for w in (True, False)}
    k = {w: int((heavy & (long == w)).sum()) for w in (True, False)}
    for col in ("abs_gap", "far", "abs_next"):
        h = float(d.loc[heavy, col].mean())
        sims = np.concatenate([pools[w][col].to_numpy()[rng.integers(0, len(pools[w]), (runs, k[w]))] for w in (True, False)
                               if k[w]], axis=1).mean(axis=1)
        out[col] = {"heavy": h, "ordinary": float(sims.mean()), "ratio": h / float(sims.mean()),
                    "chance_by_luck": float((sims >= h).mean())}
    past = lambda x: float((x["far"] > 2).mean())  # noqa: E731
    out["past_2_moves"] = {"heavy": past(d[heavy]), "ordinary": past(d[~heavy])}
    return out


def rule(load_tonight: float, threshold: float, keep: float) -> float:
    """The size multiplier for a trade held over tonight: `keep` when the load passes the threshold, else 1."""
    return keep if load_tonight >= threshold else 1.0
