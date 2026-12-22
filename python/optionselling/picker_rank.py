"""The picker's learned ranking (version 1): which of today's moving stocks to trade, and which way, by what the desk's
standard trade made on every past candidate.

It sits on top of the stock forecaster: the forecaster says how likely a big move is each way, this learns which of
those calls paid after stops, gaps and costs. Every stock that passes the picker's filters and movement scan
(stock_picker.py) gives two candidates a day, an up trade (calls) and a down trade (puts), so it ranks sides as well as
stocks. The forecasts it trains on are walk-forward ones (stock_forecaster.walk_forward): never a forecast from a model
that had seen that day.

The label is the standard trade's result in R (stock_forecaster.trades): in at the next open, stop 1 ATR, target 2,
out after 5 sessions, after costs, with gaps through the stop filled at the open.
"""
from __future__ import annotations

import numpy as np
import pandas as pd

from . import stock_picker as sp
from .stock_forecaster import THREADS

FORECASTS = ("for_side", "against_side", "lean", "exp_move", "exp_against", "own1")
SCAN = ("vol_ratio", "range_atr", "side_gap", "side_move", "side_ret5", "side_loc", "side_break20", "side_break55", "side",
        "v0_side_score", "turnover_log")
MARKET = ("f_vix", "f_vix_chg5", "side_mkt5", "side_mkt20", "side_breadth50", "f_mkt_volx", "f_quarter_day", "cost_r")


def scan(p: pd.DataFrame, s: sp.PickerSettings = sp.DEFAULT) -> pd.DataFrame:
    """The picker's measures for every row of the stock panel at once (the same numbers as stock_picker.measures), with
    the rows that pass its turnover filter and movement scan marked in `moving`. The price filter is left out: past
    prices are adjusted for later splits."""
    d = pd.DataFrame({
        "vol_ratio": np.exp(p["f_volx"]), "range_atr": p["f_range"], "gap_atr": p["f_gap"], "move_atr": p["f_gap"] + p["f_body"],
        "ret5_atr": (1 - np.exp(-p["f_ret5"] * np.sqrt(5) * p["normal_day"])) * p["close"] / p["atr_prev"], "close_loc": p["f_cloc"],
        "break20": np.sign((p["f_hi20"] > 0).astype(int) - (p["f_lo20"] < 0).astype(int)),
        "break55": np.sign((p["f_hi55"] > 0).astype(int) - (p["f_lo55"] < 0).astype(int)),
        "turnover_log": np.log10(p["turnover20"])}, index=p.index)
    d["moving"] = (p["turnover20"] >= s.min_turnover) & (
        (d["vol_ratio"] >= s.vol_ratio) | (d["range_atr"] >= s.range_atr) | (d["gap_atr"].abs() >= s.gap_atr)
        | (d["move_atr"].abs() >= s.move_atr) | (d["break20"] != 0))
    trend = d["move_atr"] + 0.25 * d["ret5_atr"] + 0.75 * d["break20"] + 0.75 * d["break55"] + d["close_loc"] - 0.5
    way = np.sign(trend)
    b20, b55 = (d["break20"] == way).astype(float), (d["break55"] == way).astype(float)
    em = np.minimum(3.0, 0.5 + 0.5 * d["move_atr"].abs() + 0.5 * b20 + 0.5 * b55)
    conf = (0.35 * ((d["vol_ratio"] - 1) / 2).clip(0, 1) + 0.25 * d["close_loc"].where(way > 0, 1 - d["close_loc"]) + 0.2 * b20
            + 0.2 * (d["ret5_atr"] * way > 0)).clip(0, 1)
    d["v0_score"] = em * conf * way
    return d


def candidates(p: pd.DataFrame, s: sp.PickerSettings = sp.DEFAULT) -> pd.DataFrame:
    """Two rows (up, down) for every moving stock and day. `p`: the panel with forecasts and the trades' r_up, r_dn, cost_r."""
    d = scan(p, s)
    keep = d["moving"] & p["p_up"].notna()
    p, d = p[keep], d[keep]
    out = []
    for side, a, b, m, n, r in ((1, "p_up", "p_dn", "up5", "dn5", "r_up"), (-1, "p_dn", "p_up", "dn5", "up5", "r_dn")):
        out.append(pd.DataFrame({
            "day": p["day"], "symbol": p["symbol"], "side": side, "r": p[r] - p["cost_r"], "gross_r": p[r],
            "for_side": p[a], "against_side": p[b], "lean": p[a] - p[b], "exp_move": side * p[m], "exp_against": -side * p[n],
            "own1": side * p["ret1"], "vol_ratio": d["vol_ratio"], "range_atr": d["range_atr"], "side_gap": side * d["gap_atr"],
            "side_move": side * d["move_atr"], "side_ret5": side * d["ret5_atr"],
            "side_loc": d["close_loc"] if side > 0 else 1 - d["close_loc"], "side_break20": side * d["break20"],
            "side_break55": side * d["break55"], "v0_side_score": side * d["v0_score"], "turnover_log": d["turnover_log"],
            "f_vix": p["f_vix"], "f_vix_chg5": p["f_vix_chg5"], "side_mkt5": side * p["f_mkt5"], "side_mkt20": side * p["f_mkt20"],
            "side_breadth50": side * (p["f_breadth50"] - 0.5), "f_mkt_volx": p["f_mkt_volx"], "f_quarter_day": p["f_quarter_day"],
            "cost_r": p["cost_r"]}))
    return pd.concat(out).sort_values(["day", "symbol", "side"]).reset_index(drop=True)


def features(forecasts: bool = True) -> list[str]:
    return list((FORECASTS if forecasts else ()) + SCAN + MARKET)


def fit(train: pd.DataFrame, feats: list[str], seed: int = 7, rounds: int = 300):
    """LightGBM in ranking mode, one group a day, with the picker's own settings (stock_picker.train_ranker)."""
    import lightgbm as lgb
    tr = train[train["r"].notna()].sort_values("day", kind="stable")
    y = sp.relevance(tr["r"])
    params = dict(objective="lambdarank", learning_rate=0.03, num_leaves=15, min_data_in_leaf=200, bagging_fraction=0.8,
                  bagging_freq=1, feature_fraction=0.8, lambda_l2=5.0, seed=seed, verbose=-1, num_threads=THREADS, max_bin=127)
    return lgb.train(params, lgb.Dataset(tr[feats].to_numpy(np.float32), y, group=tr.groupby("day", sort=True).size().to_numpy()),
                     num_boost_round=rounds)


def walk_forward(c: pd.DataFrame, feats: list[str], first: int = 2017, last: int = 2026, seed: int = 7, rounds: int = 300) -> pd.Series:
    out = []
    for y in range(first, last + 1):
        te = c[c["day"].dt.year == y]
        tr = c[c["day"] < te["day"].min() - pd.Timedelta(days=14)]
        out.append(pd.Series(fit(tr, feats, seed, rounds).predict(te[feats].to_numpy(np.float32)), index=te.index))
    return pd.concat(out)


def top(c: pd.DataFrame, score: pd.Series, k: int = 5) -> pd.DataFrame:
    """The day's best `k` trades by `score`, one side a stock."""
    d = c.assign(score=score).dropna(subset=["score", "r"])
    d = d.sort_values(["day", "score"], ascending=[True, False], kind="stable").drop_duplicates(["day", "symbol"])
    return d.groupby("day").head(k)
