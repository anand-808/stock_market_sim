"""The stock forecaster (expansion plan Part 1, phase 2): which F&O stocks can move big in the next five sessions,
and which way.

One model reads every stock on every day after the close and gives, per stock:
    p_up      the chance that a close in the next 5 sessions is BIG normal days above today's (an up breakout)
    p_dn      the same below (a down breakout)
    up5, dn5  how far the best and worst close of those sessions are likely to be, in normal days
    ret1      the next session's move against the market, in normal days (used by the index roll-up)
`lists` turns that into two separate lists, up and down, ranked by the model's confidence, with no limit on how many.
A down breakout on a stock without F&O is marked watch-only. Trading the options of a listed stock is a separate thing
(stock_picker.py): nothing here opens a trade.

Units. A stock's "normal day" is its volatility: the root mean square of its 20-day and 250-day daily volatility. The
20-day figure alone would call any stock waking from a quiet spell a big mover. No price, name or sector goes in as an
input: today's F&O list is made of stocks that did well enough to be on it, so a model that knew the names would learn
who survived. Sectors are used only to compare a stock with its peers.

Splits. Yearly walk-forward: the model for year Y is fitted on the years before it, with the last 10 sessions
dropped because their outcomes reach into Y. The repo's agreed periods are read from those same unseen forecasts:
choose on 2024, 2025 is the hold-out, 2026 confirms.
"""
from __future__ import annotations

import math
import os
from dataclasses import dataclass
from pathlib import Path

import numpy as np
import pandas as pd

from . import chart_model as cm
from . import market_data as md

STOCKS = Path(__file__).resolve().parent / "trained" / "stocks"
HORIZON = 5
BIG = 3.0            # normal days: about one stock in nine does this in five sessions, each way
START = "2007-01-01"
MIN_TURNOVER = 5e7   # rupees a day over 20 sessions: thinner days are left out of training and scoring
EMBARGO = 10         # sessions dropped at the end of each training period
THREADS = int(os.environ.get("LGB_THREADS", os.cpu_count() or 4))
HEADS = ("p_up", "p_dn", "up5", "dn5", "ret1")


def sectors(path: Path | None = None) -> dict[str, str]:
    df = pd.read_csv(path or STOCKS / "sectors.csv")
    return dict(zip(df["symbol"], df["sector"]))


# ---- prices ----------------------------------------------------------------------------------------------------------

def join_breaks(df: pd.DataFrame, limit: float = 0.3) -> pd.DataFrame:
    """Older prices rescaled where a share split, bonus or demerger was left in: an open more than 30% (log) from the
    last close. A real crash falls during the day (Yes Bank, March 2020), so its open is near the last close."""
    gap = np.log(df["open"] / df["close"].shift(1))
    bad = gap[gap.abs() > limit]
    if bad.empty:
        return df
    df = df.copy()
    f = pd.Series(1.0, index=df.index)
    for day, g in bad.items():
        f[df.index < day] *= math.exp(g)
    for c in ("open", "high", "low", "close"):
        df[c] = df[c] * f
    df["volume"] = df["volume"] / f
    return df


def load(root: Path, min_rows: int = 120) -> tuple[dict[str, pd.DataFrame], pd.DataFrame, pd.Series]:
    """{symbol: daily bars}, Nifty's bars and the India VIX close from a chart data folder (market_data's layout)."""
    stocks = {}
    for _, (row, df) in md.load_daily(root, kinds=("fo_stock",), min_rows=min_rows).items():
        df = df[(df[["open", "high", "low", "volume"]] > 0).all(axis=1)]     # no holiday rows, no half-empty bars
        stocks[row["symbol"].replace(".NS", "")] = join_breaks(df)[START:]
    nifty = md.clean_daily(md.read_bars(root, "nifty"))[START:]
    vix = md.read_bars(root, "india_vix")["close"]
    return {s: d for s, d in stocks.items() if len(d) >= min_rows}, nifty, vix


# ---- inputs ------------------------------------------------------------------------------------------------------------

def normal_day(close: pd.Series) -> pd.Series:
    r = np.log(close).diff()
    s20 = r.rolling(20, min_periods=15).std()
    s250 = r.rolling(250, min_periods=60).std()
    return np.sqrt((s20 ** 2 + s250.fillna(s20) ** 2) / 2)


def _rank(s: pd.Series, n: int = 250) -> pd.Series:
    return s.rolling(n, min_periods=60).rank(pct=True)


def stock_frame(df: pd.DataFrame, nifty: pd.DataFrame, vix: pd.Series) -> pd.DataFrame:
    """One stock's inputs (f_), outcomes (t_) and the plain columns the lists show, for every day."""
    c, o, h, lo, v = (df[k] for k in ("close", "open", "high", "low", "volume"))
    lc = np.log(c)
    r = lc.diff()
    nd = normal_day(c)
    f = pd.DataFrame(index=df.index)
    f["close"], f["normal_day"] = c, nd
    turnover = (c * v).rolling(20, min_periods=10).mean()
    f["turnover20"] = turnover
    # chart
    for k in (1, 2, 3, 5, 10, 20, 60, 120, 250):
        f[f"f_ret{k}"] = (lc - lc.shift(k)) / (nd * math.sqrt(k))
    for n in (10, 20, 50, 100, 200):
        ma = c.rolling(n, min_periods=n // 2).mean()
        f[f"f_ma{n}"] = (lc - np.log(ma)) / nd
        if n in (20, 50, 200):
            f[f"f_slope{n}"] = (np.log(ma) - np.log(ma.shift(5))) / nd
    f["f_rsi14"] = cm._rsi(c)
    f["f_rsi3"] = cm._rsi(c, 3)
    tr = pd.concat([h - lo, (h - c.shift(1)).abs(), (lo - c.shift(1)).abs()], axis=1).max(axis=1)
    atr = tr.rolling(14, min_periods=10).mean()
    f["atr"] = atr
    prev_atr = tr.shift(1).rolling(14, min_periods=10).mean()
    f["atr_prev"] = prev_atr
    f["f_range"] = (h - lo) / prev_atr
    f["f_gap"] = (o - c.shift(1)) / prev_atr
    f["f_body"] = (c - o) / prev_atr
    f["f_cloc"] = ((c - lo) / (h - lo).replace(0, np.nan)).fillna(0.5)
    f["f_cloc5"] = f["f_cloc"].rolling(5).mean()
    # breakouts: distance to the older highs and lows (today left out), how long the base is, how tight the range
    for n in (20, 55, 250):
        hh, ll = h.shift(1).rolling(n, min_periods=n // 2).max(), lo.shift(1).rolling(n, min_periods=n // 2).min()
        f[f"f_hi{n}"] = (lc - np.log(hh)) / nd
        f[f"f_lo{n}"] = (lc - np.log(ll)) / nd
        if n in (20, 55):
            f[f"high{n}"], f[f"low{n}"] = hh, ll
    f["f_width20"] = np.log(h.rolling(20).max() / lo.rolling(20).min()) / nd
    f["f_days_hi"] = h.rolling(250, min_periods=60).apply(lambda x: len(x) - 1 - np.argmax(x), raw=True)
    f["f_days_lo"] = lo.rolling(250, min_periods=60).apply(lambda x: len(x) - 1 - np.argmin(x), raw=True)
    bw = c.rolling(20).std() / c.rolling(20).mean()
    f["f_squeeze"] = _rank(bw)
    f["f_tight5"] = tr.rolling(5).mean() / tr.rolling(50, min_periods=25).mean()
    # volatility
    s5, s20, s60 = (r.rolling(n, min_periods=max(4, n // 2)).std() for n in (5, 20, 60))
    s250 = r.rolling(250, min_periods=60).std()
    f["f_vol5_20"], f["f_vol20_60"], f["f_vol20_250"] = np.log(s5 / s20), np.log(s20 / s60), np.log(s20 / s250)
    f["f_vol_level"] = np.log(nd)
    f["f_max20"], f["f_min20"] = r.rolling(20).max() / nd, r.rolling(20).min() / nd
    f["f_skew60"] = r.rolling(60, min_periods=40).skew()
    # volume
    av = v.rolling(20, min_periods=10).mean()
    f["f_volx"] = np.log((v / av.shift(1)).clip(0.05, 50))
    f["f_vol3"] = np.log((v.rolling(3).mean() / av.shift(3)).clip(0.05, 50))
    f["f_vol20_120"] = np.log(av / v.rolling(120, min_periods=60).mean())
    up_v = v.where(r > 0, 0.0).rolling(20).sum() / v.rolling(20).sum()
    f["f_upvol20"] = up_v
    f["f_volx_dir"] = f["f_volx"].clip(lower=0) * np.sign(r)
    f["f_turnover"] = np.log10(turnover)
    # a results-like day: a big move on heavy volume; about 63 sessions apart when it is the quarterly results
    jump = (r.abs() > 2 * nd.shift(1)) & (v > 2 * av.shift(1))
    pos = pd.Series(np.arange(len(df)), index=df.index)
    last = pos.where(jump).ffill()
    f["f_since_jump"] = (pos - last).clip(upper=130).fillna(130)
    f["f_jump_dir"] = (np.sign(r) * r.abs() / nd.shift(1)).where(jump).ffill(limit=60).fillna(0).clip(-6, 6)
    # the market and the stock against it
    n_r = np.log(nifty["close"]).diff().reindex(df.index)
    cov = r.rolling(120, min_periods=60).cov(n_r)
    beta = (cov / n_r.rolling(120, min_periods=60).var()).clip(-1, 4)
    f["f_beta"] = beta
    b0 = beta.fillna(1.0)
    own = r - b0.shift(1).fillna(1.0) * n_r.fillna(0)
    f["own"] = own
    for k in (1, 5, 20, 60):
        f[f"f_own{k}"] = own.rolling(k).sum() / (nd * math.sqrt(k))
    f["f_own_share"] = own.rolling(60, min_periods=40).std() / r.rolling(60, min_periods=40).std()
    nl = np.log(nifty["close"])
    n_nd = normal_day(nifty["close"])
    for k in (1, 5, 20, 60):
        f[f"f_mkt{k}"] = ((nl - nl.shift(k)) / (n_nd * math.sqrt(k))).reindex(df.index).ffill(limit=3)
    vx = vix.reindex(df.index.union(vix.index)).ffill(limit=3).reindex(df.index)
    f["f_vix"] = np.log(vx)
    f["f_vix_chg5"] = np.log(vx / vx.shift(5))
    f["f_day"] = df.index.dayofweek
    # sessions into the calendar quarter: results come in weeks 2 to 7
    f["f_quarter_day"] = (df.index - df.index.to_period("Q").start_time).days
    # outcomes
    fut = np.column_stack([lc.shift(-k) for k in range(1, HORIZON + 1)]) - lc.to_numpy()[:, None]
    full = ~np.isnan(fut).any(axis=1)
    s = nd.to_numpy()
    f["t_up5"] = np.where(full, np.max(np.nan_to_num(fut), axis=1), np.nan) / s
    f["t_dn5"] = np.where(full, np.min(np.nan_to_num(fut), axis=1), np.nan) / s
    f["t_ret5"] = fut[:, -1] / s
    f["t_ret1"] = fut[:, 0] / s
    return f


def panel(stocks: dict[str, pd.DataFrame], nifty: pd.DataFrame, vix: pd.Series, keep_last: bool = True) -> pd.DataFrame:
    """Every stock's frame in one table, with the columns that need the other stocks: sector and market breadth, and
    each stock's rank that day. Rows with too little history or turnover are dropped."""
    sec = sectors()
    frames = []
    for sym, df in stocks.items():
        f = stock_frame(df, nifty, vix)
        f["symbol"], f["sector"] = sym, sec.get(sym, "Unmapped")
        frames.append(f.iloc[60:])
    p = pd.concat(frames)
    p.index.name = "day"
    p = p.reset_index()
    p = p[p["normal_day"].gt(0) & p["f_ret60"].notna()].copy()
    # peers: the sector's average move without the stock itself
    for k in (1, 5, 20):
        g = p.groupby(["day", "sector"])[f"f_own{k}"]
        n, tot = g.transform("count"), g.transform("sum")
        p[f"f_sector{k}"] = ((tot - p[f"f_own{k}"]) / (n - 1)).where((n > 2) & (p["sector"] != "Unmapped"))
    by = p.groupby("day")
    p["f_breadth50"] = by["f_ma50"].transform(lambda x: (x > 0).mean())
    p["f_breadth_hi"] = by["f_hi20"].transform(lambda x: (x > 0).mean())
    p["f_breadth_lo"] = by["f_lo20"].transform(lambda x: (x < 0).mean())
    p["f_mkt_volx"] = by["f_volx"].transform("median")
    for k in ("f_ret5", "f_ret20", "f_ret120", "f_volx", "f_vol_level", "f_vol20_250", "f_own20"):
        p[k.replace("f_", "f_rk_")] = by[k].rank(pct=True)
    # the next session's move without the market's: what the index roll-up can add to an index-only model
    p["t_own1"] = p["t_ret1"] - by["t_ret1"].transform("mean")
    p["y_up"] = np.where(p["t_up5"].notna(), (p["t_up5"] >= BIG).astype(float), np.nan)
    p["y_dn"] = np.where(p["t_dn5"].notna(), (p["t_dn5"] <= -BIG).astype(float), np.nan)
    p = p[p["turnover20"] >= MIN_TURNOVER]
    cols = [c for c in p if c.startswith(("f_", "t_"))]
    p[cols] = p[cols].astype(np.float32)
    return p.sort_values(["day", "symbol"]).reset_index(drop=True)


def inputs(p: pd.DataFrame) -> list[str]:
    return [c for c in p.columns if c.startswith("f_")]


# ---- models -------------------------------------------------------------------------------------------------------------

@dataclass(frozen=True)
class TreeSettings:
    rounds: int = 350
    learning_rate: float = 0.04
    num_leaves: int = 31
    min_leaf: int = 400
    threads: int = THREADS


HEAD_SPEC = {
    "p_up": ("y_up", dict(objective="binary")),
    "p_dn": ("y_dn", dict(objective="binary")),
    "up5": ("t_up5", dict(objective="huber", alpha=2.0)),
    "dn5": ("t_dn5", dict(objective="huber", alpha=2.0)),
    "ret1": ("t_own1", dict(objective="huber", alpha=1.0)),
}


def fit(train: pd.DataFrame, feats: list[str], heads=HEADS, s: TreeSettings = TreeSettings(), seed: int = 0) -> dict:
    """One LightGBM model per head on the rows whose outcome is known."""
    import lightgbm as lgb

    out = {}
    base = dict(learning_rate=s.learning_rate, num_leaves=s.num_leaves, min_data_in_leaf=s.min_leaf, feature_fraction=0.6,
                bagging_fraction=0.7, bagging_freq=1, lambda_l2=5.0, max_bin=127, verbose=-1, num_threads=s.threads,
                seed=seed)
    x = train[feats].to_numpy(np.float32)
    for h in heads:
        target, obj = HEAD_SPEC[h]
        y = train[target].to_numpy(np.float64)
        ok = np.isfinite(y)
        yy = y[ok] if obj["objective"] == "binary" else np.clip(y[ok], -8, 8)
        out[h] = lgb.train({**base, **obj}, lgb.Dataset(x[ok], yy, feature_name=list(feats)), num_boost_round=s.rounds)
    return out


def predict(models: dict, p: pd.DataFrame, feats: list[str]) -> pd.DataFrame:
    x = p[feats].to_numpy(np.float32)
    return pd.DataFrame({h: m.predict(x) for h, m in models.items()}, index=p.index)


def walk_forward(p: pd.DataFrame, feats: list[str], first: int = 2014, last: int = 2026, heads=HEADS, thin: int = 2,
                 s: TreeSettings = TreeSettings(), seed: int = 0, log=print, shuffle: bool = False) -> pd.DataFrame:
    """Forecasts for every row from `first` on, each year's from a model fitted on the years before it.

    thin: fit on every `thin`-th session (neighbouring days share four of their five outcome sessions, so little is
    lost). shuffle: the luck check, with outcomes swapped between the stocks of the same day."""
    days = np.sort(p["day"].unique())
    order = pd.Series(np.arange(len(days)), index=days)
    pos = p["day"].map(order)
    rng = np.random.default_rng(seed)
    if shuffle:
        p = p.copy()
        ts = ["y_up", "y_dn", "t_up5", "t_dn5", "t_own1"]
        idx = p.groupby("day").indices
        take = np.arange(len(p))
        for ix in idx.values():
            take[ix] = rng.permutation(ix)
        p[ts] = p[ts].to_numpy()[take]
    out = []
    for year in range(first, last + 1):
        test = p["day"].dt.year == year
        if not test.any():
            continue
        cut = pos[test].min() - EMBARGO
        tr = p[(pos < cut) & (pos % thin == 0)]
        models = fit(tr, feats, heads, s, seed)
        out.append(predict(models, p[test], feats))
        log(f"  {year}: fitted on {len(tr):,} rows, forecast {int(test.sum()):,}")
    return pd.concat(out)


# ---- scores ---------------------------------------------------------------------------------------------------------------

def auc(y: np.ndarray, s: np.ndarray) -> float:
    ok = np.isfinite(y) & np.isfinite(s)
    y, s = y[ok], s[ok]
    n1 = y.sum()
    n0 = len(y) - n1
    if n1 == 0 or n0 == 0:
        return float("nan")
    r = pd.Series(s).rank().to_numpy()
    return float((r[y == 1].sum() - n1 * (n1 + 1) / 2) / (n1 * n0))


def day_scores(p: pd.DataFrame, score: str, y: str, k: int = 10, opposite: str | None = None) -> dict:
    """How a daily ranking did: the average of each day's AUC, the hit rate of the day's top `k` against that day's
    base rate, and how often the top `k` went big the other way."""
    d = p[["day", score, y] + ([opposite] if opposite else [])].dropna()
    n = d.groupby("day")[y].transform("size")
    d = d[n >= 3 * k]
    r = d.groupby("day")[score].rank(ascending=False, method="first")
    top = d[r <= k]
    base = d.groupby("day")[y].mean()
    hit = top.groupby("day")[y].mean()
    pos = d.groupby("day")[y].transform("sum")
    m = d[(pos > 0) & (pos < n[d.index])]
    rk = m.groupby("day")[score].rank()
    g = pd.DataFrame({"day": m["day"], "r": rk.where(m[y] == 1), "y": m[y]}).groupby("day")
    n1, tot, cnt = g["y"].sum(), g["r"].sum(), g["y"].size()
    a = (tot - n1 * (n1 + 1) / 2) / (n1 * (cnt - n1))
    out = {"days": int(len(hit)), "auc_in_day": float(a.mean()), "hit": float(hit.mean()), "base": float(base.mean()),
           "lift": float(hit.mean() / base.mean()) if base.mean() else float("nan"),
           "auc": auc(d[y].to_numpy(), d[score].to_numpy())}
    if opposite:
        out["opposite"] = float(top[opposite].mean())
        out["opposite_base"] = float(d.groupby("day")[opposite].mean().mean())
    return out


def calibration(p: pd.DataFrame, prob: str, y: str, bins=(0, .05, .1, .15, .2, .25, .3, .4, .5, 1)) -> list[dict]:
    d = p[[prob, y]].dropna()
    g = d.groupby(pd.cut(d[prob], bins), observed=True)
    return [{"from": float(k.left), "to": float(k.right), "said": float(v[prob].mean()), "happened": float(v[y].mean()),
             "n": int(len(v))} for k, v in g]


# ---- the two lists ----------------------------------------------------------------------------------------------------------

def lists(rows: pd.DataFrame, fo: set[str] | None = None) -> dict[str, list[dict]]:
    """One day's forecasts as two lists, up and down, each ranked by confidence with no limit: every stock whose chance
    is above the usual rate for that side (columns base_up, base_dn, or the day's average). `rows` needs the panel's
    plain columns and the forecasts. A down breakout on a stock outside `fo` (the F&O list) is watch-only."""
    out = {}
    for side, prob, move, base, level in (("up", "p_up", "up5", "base_up", "high20"), ("down", "p_dn", "dn5", "base_dn", "low20")):
        usual = rows[base] if base in rows else rows[prob].mean()
        d = rows[rows[prob] > usual].sort_values(prob, ascending=False)
        out[side] = [{
            "rank": i + 1, "symbol": r["symbol"], "sector": r["sector"], "confidence": float(r[prob]),
            "against": float(r["p_dn" if side == "up" else "p_up"]), "close": float(r["close"]),
            "expected_move_pct": float((math.exp(r[move] * r["normal_day"]) - 1) * 100),
            "breakout_level": float(r[level]), "already_broken": bool(r["close"] > r[level] if side == "up" else r["close"] < r[level]),
            "volume_x": float(math.exp(r["f_volx"])), "atr": float(r["atr"]),
            "tradable": bool(fo is None or r["symbol"] in fo), "watch_only": bool(side == "down" and fo is not None and r["symbol"] not in fo),
        } for i, (_, r) in enumerate(d.iterrows())]
    return out


# ---- the standard trade on a forecast (how the lists are judged in money) ------------------------------------------------------

RS_PER_R = 2_500.0      # rupees lost at the stop
COST = 0.001            # both sides, as a share of the price (the picker's figure: brokerage, taxes, slippage)


def trades(stocks: dict[str, pd.DataFrame], stop: float = 1.0, target: float = 2.0) -> pd.DataFrame:
    """The desk's standard trade for every stock and day, up and down: in at the next open, stop `stop` ATR, target
    `target` ATRs, out at the close of the 5th session. A day that opens past the stop fills at the open; a day that
    touches both counts as the stop. Columns r_up, r_dn (in R, before costs) and cost_r (the cost in R)."""
    out = []
    for sym, df in stocks.items():
        c, o, h, lo = (df[k] for k in ("close", "open", "high", "low"))
        tr = pd.concat([h - lo, (h - c.shift(1)).abs(), (lo - c.shift(1)).abs()], axis=1).max(axis=1)
        risk = (tr.rolling(14, min_periods=10).mean() * stop).to_numpy()[:, None]
        entry = o.shift(-1).to_numpy()[:, None]
        fut = {k: (np.column_stack([s.shift(-i) for i in range(1, HORIZON + 1)]) - entry) / risk
               for k, s in (("o", o), ("h", h), ("l", lo), ("c", c))}
        ok = ~np.isnan(fut["c"]).any(axis=1) & np.isfinite(risk[:, 0])
        res = {"day": df.index, "symbol": sym, "cost_r": COST * entry[:, 0] / risk[:, 0]}
        for side, sg, fav, adv in (("r_up", 1, "h", "l"), ("r_dn", -1, "l", "h")):
            x = _paths(sg * fut["o"], sg * fut["c"], sg * fut[fav], sg * fut[adv], target / stop)
            res[side] = np.where(ok, x, np.nan)
        out.append(pd.DataFrame(res))
    return pd.concat(out, ignore_index=True)


def _paths(o, c, fav, adv, target: float) -> np.ndarray:
    n = len(o)
    r, open_ = np.full(n, np.nan), np.ones(n, bool)
    for k in range(o.shape[1]):
        for hit, val in ((o[:, k] <= -1, o[:, k]), (o[:, k] >= target, o[:, k]), (adv[:, k] <= -1, -1.0), (fav[:, k] >= target, target)):
            m = open_ & hit
            r[m] = val[m] if isinstance(val, np.ndarray) else val
            open_ &= ~m
    r[open_] = c[open_, -1]
    return r
