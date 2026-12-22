"""Daily index weights for Nifty 50 and Bank Nifty, from a few full weight lists and each stock's price.

NSE's own weight file refuses scripted requests, so the real weights come from index funds, which hold the index and
publish every holding: trained/stocks/index_weights.csv keeps each full list found (day, index, symbol, weight in %,
source). Between lists a weight only moves with its stock's price, so:

    units_i(a) = weight_i(a) / price_i(a)          the stock's free-float size, up to one constant per list
    weight_i(t) = units_i(t) * price_i(t) / sum_j(units_j(t) * price_j(t))

units(t) is the last list's before `t` going forward (what the desk can know live), or, for past days between two
lists, moves from one list's to the next's (capping and share-count changes are spread over the gap). Days before the
first list keep its units, with the members that were in the index that day (nifty_changes.csv, banknifty_changes.csv).
A former member never seen in a list gets `SMALL` (dropped stocks are the index's smallest). `accuracy` says how far a
list carried forward is from the next real one, and `tracking` how well the weights rebuild the index's own moves.
"""
from __future__ import annotations

from pathlib import Path

import numpy as np
import pandas as pd

HERE = Path(__file__).resolve().parent / "trained" / "stocks"
SMALL = 0.5     # %, a former member's weight on its last day in the index
# Yes Bank's share count grew many times over in the March 2020 rescue, so its later units say nothing about before
RESET = {"YESBANK": pd.Timestamp("2020-03-19")}


def lists(index: str, path: Path | None = None) -> pd.DataFrame:
    """The full weight lists of one index: a frame of days by symbols, in %, each list scaled to 100."""
    df = pd.read_csv(path or HERE / "index_weights.csv", parse_dates=["day"])
    df = df[df["index"] == index]
    w = df.pivot(index="day", columns="symbol", values="weight").sort_index()
    return w.div(w.sum(axis=1), axis=0) * 100


def members(index: str, days: pd.DatetimeIndex, path: Path | None = None) -> pd.DataFrame:
    """True where a symbol was in the index on a day: the newest list's members, walked back through the changes."""
    ch = pd.read_csv(path or HERE / f"{index}_changes.csv", parse_dates=["day"])
    now = set(lists(index).iloc[-1].dropna().index)
    symbols = sorted(now | set(ch["added"].dropna()) | set(ch["removed"].dropna()) | set(lists(index).columns))
    out = pd.DataFrame(False, index=days, columns=symbols)
    cur = set(now)
    hi = pd.Timestamp.max
    for day, g in list(ch.groupby("day"))[::-1]:
        m = (days >= day) & (days < hi)
        out.loc[m, sorted(cur)] = True
        cur -= set(g["added"].dropna())
        cur |= set(g["removed"].dropna())
        hi = day
    out.loc[days < hi, sorted(cur)] = True
    if index == "banknifty":     # the older member changes are not on file: a listed name counts only where it was seen
        first = lists(index).iloc[0].dropna().index
        out.loc[days < lists(index).index[0], [s for s in symbols if s not in first and s != "YESBANK"]] = False
    return out


def daily(index: str, closes: pd.DataFrame, live: bool = False, path: Path | None = None) -> pd.DataFrame:
    """Weights (shares of 1) for every day of `closes` (columns: NSE symbols). Symbols with no price that day are left
    out and the rest scaled up. live=True never looks at a list dated after the day (before the first list: that
    list's units, which hold no price information)."""
    w = lists(index, path)
    px = closes.ffill(limit=10)
    mem = members(index, closes.index)
    syms = [s for s in mem.columns if s in closes.columns]
    units = pd.DataFrame(np.nan, index=w.index, columns=syms)
    for d in w.index:
        at = px.index[px.index <= d]
        ref = px.loc[at[-1]] if len(at) else px.iloc[0]
        have = [s for s in syms if s in w.columns and np.isfinite(w.at[d, s])]
        if not len(at):
            continue
        u = w.loc[d, have] / ref[have]
        units.loc[d, have] = u
    # one constant per list: match the lists on the stocks they share, in value terms on the later day
    lst = units.dropna(how="all")
    for a, b in zip(lst.index[:-1], lst.index[1:]):
        both = lst.columns[lst.loc[a].notna() & lst.loc[b].notna()]
        ref = px.loc[px.index[px.index <= b][-1], both]
        units.loc[b] = units.loc[b] * float((lst.loc[a, both] * ref).sum() / (lst.loc[b, both] * ref).sum())
        lst = units.dropna(how="all")
    full = units.reindex(units.index.union(closes.index)).sort_index()
    full = full.ffill().bfill() if live else full.interpolate(method="time").bfill()
    full = full.reindex(closes.index)
    value = (full * px[syms]).where(mem[syms])
    for s, day in RESET.items():
        if s in value:
            value.loc[value.index < day, s] = np.nan
    # former members never seen in a list: SMALL on their last day in the index, moved with price before that
    total = value.sum(axis=1)
    for s in syms:
        days = mem.index[mem[s] & px[s].notna()]
        if units[s].notna().any():
            if s not in RESET:
                continue
            days = days[days < RESET[s]]
        if len(days):
            last = days[-60] if s in RESET and len(days) > 60 else days[-1]     # before the rescue week's fall
            value.loc[days, s] = px.loc[days, s] / px.at[last, s] * SMALL / 100 * total[last]
    return value.div(value.sum(axis=1), axis=0)


def accuracy(index: str, closes: pd.DataFrame) -> list[dict]:
    """Each list carried forward by price alone to the next one, against the real next list."""
    w = lists(index)
    out = []
    px = closes.ffill(limit=10)
    for a, b in zip(w.index[:-1], w.index[1:]):
        ra, rb = px.loc[px.index[px.index <= a][-1]], px.loc[px.index[px.index <= b][-1]]
        est = w.loc[a].dropna()
        est = est * (rb[est.index] / ra[est.index])
        est = est / est.sum() * 100
        real = w.loc[b].dropna()
        d = (est.reindex(real.index.union(est.index)).fillna(0) - real.reindex(real.index.union(est.index)).fillna(0))
        out.append({"from": a.date().isoformat(), "to": b.date().isoformat(), "days": int((b - a).days),
                    "mean_error_pct_points": float(d.abs().mean()), "largest_error": float(d.abs().max()),
                    "largest_symbol": str(d.abs().idxmax()), "weight_in_wrong_place": float(d.abs().sum() / 2)})
    return out


def tracking(index: str, closes: pd.DataFrame, index_close: pd.Series) -> pd.DataFrame:
    """How well yesterday's weights times today's stock moves rebuild the index's move, per year."""
    w = daily(index, closes)
    r = closes.ffill(limit=10).pct_change(fill_method=None)
    syms = w.columns
    est = (w.shift(1) * r[syms]).sum(axis=1, min_count=5) / w.shift(1).where(r[syms].notna()).sum(axis=1)
    real = index_close.pct_change()
    df = pd.DataFrame({"est": est, "real": real}).dropna()
    g = df.groupby(df.index.year)
    return pd.DataFrame({"corr": g.apply(lambda x: x["est"].corr(x["real"])),
                         "mean_abs_gap_pct": g.apply(lambda x: (x["est"] - x["real"]).abs().mean() * 100)})
