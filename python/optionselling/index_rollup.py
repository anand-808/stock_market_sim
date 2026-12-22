"""Stock forecasts added up into the index, by that day's weights (expansion plan Part 1, "Roll-up into the index").

`columns` turns one day's stock forecasts (stock_forecaster.py) and the index weights (index_weights.py) into a few
new inputs for the Nifty and Bank Nifty models:
    ru_lean        weighted chance of an up breakout minus a down one
    ru_big         weighted chance of either
    ru_up5, ru_dn5 weighted best and worst close expected in 5 sessions
    ru_own1        weighted next-session move against the average stock
    ru_top5        the same lean over the five heaviest stocks only
    ru_share_up    the share of index weight leaning up
    ru_spread      how much the stocks' leans disagree (wide: their moves cancel inside the index)
    ru_break_up    the share of index weight above its 20-day high now; ru_break_dn below its 20-day low
    ru_results     the share of index weight reporting before the next open

`compare` is the test the plan asks for: the same index model, fitted year by year on the same rows, with and without
these columns.
"""
from __future__ import annotations

import numpy as np
import pandas as pd

from . import chart_model as cm
from .stock_forecaster import THREADS

COLUMNS = ("ru_lean", "ru_big", "ru_up5", "ru_dn5", "ru_own1", "ru_top5", "ru_share_up", "ru_spread", "ru_break_up",
           "ru_break_dn", "ru_results")
MIN_COVER = 0.6      # a day counts only when stocks holding this share of the weight have forecasts


def columns(p: pd.DataFrame, weights: pd.DataFrame, results_load: pd.Series | None = None) -> pd.DataFrame:
    """One row a day. `p`: the stock panel with forecasts (day, symbol, p_up, p_dn, up5, dn5, ret1, f_hi20, f_lo20)."""
    w = weights.stack().rename("w").reset_index()
    w.columns = ["day", "symbol", "w"]
    d = p[["day", "symbol", "p_up", "p_dn", "up5", "dn5", "ret1", "f_hi20", "f_lo20"]].merge(w[w["w"] > 0], on=["day", "symbol"])
    d = d[d["p_up"].notna()]
    cover = d.groupby("day")["w"].sum()
    d["w"] = d["w"] / d["day"].map(cover)
    d["lean"] = d["p_up"] - d["p_dn"]
    top = d[d.groupby("day")["w"].rank(ascending=False, method="first") <= 5]
    s = lambda x, by=d: (x * by["w"]).groupby(by["day"]).sum()  # noqa: E731
    out = pd.DataFrame({
        "ru_lean": s(d["lean"]), "ru_big": s(d["p_up"] + d["p_dn"]), "ru_up5": s(d["up5"]), "ru_dn5": s(d["dn5"]),
        "ru_own1": s(d["ret1"]), "ru_top5": s(top["lean"], top) / top.groupby("day")["w"].sum(),
        "ru_share_up": s((d["lean"] > 0).astype(float)), "ru_break_up": s((d["f_hi20"] > 0).astype(float)),
        "ru_break_dn": s((d["f_lo20"] < 0).astype(float)),
    })
    out["ru_spread"] = np.sqrt((s(d["lean"] ** 2) - out["ru_lean"] ** 2).clip(lower=0))
    out["ru_results"] = results_load.reindex(out.index).fillna(0.0) if results_load is not None else 0.0
    return out.loc[cover[cover >= MIN_COVER].index, list(COLUMNS)]


def dataset(index_bars: dict[str, pd.DataFrame], vix: pd.Series, roll: dict[str, pd.DataFrame]) -> pd.DataFrame:
    """Both indices' daily rows: the chart model's own summary inputs (x_), its targets (t_, r_) and the roll-up."""
    out = []
    for k, bars in index_bars.items():
        f = cm.market_frame(bars, vix).join(roll[k], how="inner")
        f["is_bank"] = float(k == "banknifty")
        f["market"] = k
        out.append(f)
    d = pd.concat(out)
    d.index.name = "day"
    return d.reset_index()


def compare(d: pd.DataFrame, extra: tuple[str, ...], first: int = 2017, last: int = 2026, seeds: int = 3,
            rounds: int = 150, targets=cm.RISK_TARGETS + ("ret1",), shuffle_extra: int | None = None) -> pd.DataFrame:
    """Year-by-year forecasts of the index's risk targets from its own inputs plus `extra`. Returns one row a day and
    index with cm's output columns; `compare` twice (extra=() and extra=COLUMNS) and score both on the same rows.
    shuffle_extra: a seed; the extra columns are then taken from other days, so only luck can help."""
    import lightgbm as lgb

    base = [c for c in d.columns if c.startswith("x_")] + ["is_bank"]
    if shuffle_extra is not None and extra:
        rng = np.random.default_rng(shuffle_extra)
        d = d.copy()
        for _, ix in d.groupby(["market", d["day"].dt.year]).indices.items():
            d.iloc[ix, [d.columns.get_loc(c) for c in extra]] = d.iloc[rng.permutation(ix)][list(extra)].to_numpy()
    feats = base + list(extra)
    names, nq = cm.output_names(), len(cm.QUANTILES)
    rows = []
    for year in range(first, last + 1):
        te = d[d["day"].dt.year == year]
        tr = d[d["day"] < te["day"].min() - pd.Timedelta(days=10)]
        clim = cm.climatology(tr[cm.TARGET_COLS].to_numpy(float))
        pred = np.tile(clim, (len(te), 1))
        for i in range(cm.N_OUT):
            quant = i < len(cm.QUANT_TARGETS) * nq
            t = cm.QUANT_TARGETS[i // nq] if quant else cm.PROB_TARGETS[i - len(cm.QUANT_TARGETS) * nq]
            if t not in targets:
                continue
            y = tr[f"t_{t}"]
            ok = y.notna()
            obj = dict(objective="quantile", alpha=cm.QUANTILES[i % nq]) if quant else dict(objective="binary")
            pr = []
            for s in range(seeds):
                m = lgb.train({**obj, "learning_rate": 0.03, "num_leaves": 7, "min_data_in_leaf": 60, "bagging_fraction": 0.8,
                               "bagging_freq": 1, "feature_fraction": 0.6, "lambda_l2": 5.0, "verbose": -1, "num_threads": THREADS,
                               "seed": s}, lgb.Dataset(tr.loc[ok, feats].to_numpy(np.float32), y[ok].to_numpy()), rounds)
                pr.append(m.predict(te[feats].to_numpy(np.float32)))
            pred[:, i] = np.mean(pr, axis=0)
        pred = cm._sort_quantiles(pred)
        r = pd.DataFrame(pred, columns=names, index=te.index)
        for j, n in enumerate(names):
            r[f"clim_{n}"] = clim[j]
        rows.append(r)
    return pd.concat(rows)


def day_losses(d: pd.DataFrame, pred: pd.DataFrame, targets=cm.RISK_TARGETS) -> pd.DataFrame:
    """Each row's loss per target over climatology's average loss for that target (1.0 = as good as past rates)."""
    names, nq = cm.output_names(), len(cm.QUANTILES)
    y = d.loc[pred.index]
    out = {}
    for t in targets:
        v = y[f"t_{t}"].to_numpy(float)
        if t in cm.QUANT_TARGETS:
            loss = lambda pre: np.mean([cm.pinball(v, pred[f"{pre}{t}_q{int(q * 100):02d}"].to_numpy(), q)  # noqa: E731
                                        for q in cm.QUANTILES], axis=0)
        else:
            loss = lambda pre: np.where(np.isnan(v), np.nan, cm.logloss(np.nan_to_num(v), pred[f"{pre}{t}"].to_numpy()))  # noqa: E731
        m, c = loss(""), loss("clim_")
        out[t] = m / np.nanmean(c)
    assert set(out) <= set(names) | set(cm.QUANT_TARGETS)
    return pd.DataFrame(out, index=pred.index)
